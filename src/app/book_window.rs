use super::{
    KindleThing,
    actions::{AssignBookPresetAction, OpenNewPresetAction},
    components::{
        BookLanguageItem, CachedBookCoverView, CachedWindowTitleBar, MutedText,
        OverrideKindleModelItem, ProgressMeter, SectionCard, SegmentedGroup, SettingRow,
        canonical_language_code, format_language_display,
    },
};
use crate::{
    appearance,
    engine::{splitter::SplitMode, typography::TocEntry},
    model::{Book, BookOverrides, Status, human_bytes},
    settings::{
        ComicPanelMode, ComicSharpen, KindleModel, MAX_COMIC_GAMMA_PCT, MAX_WORDWISE_DIFFICULTY,
        MIN_COMIC_GAMMA_PCT, MIN_WORDWISE_DIFFICULTY, PdfMode, SavedTypographyPreset, Settings,
        SpreadMode,
    },
};
use gpui_kit::{
    assets::IconName as I,
    component::{
        ActiveTheme as _, Disableable as _, Icon, IndexPath, Sizable as _,
        button::{Button, ButtonVariants as _},
        input::{Input, InputEvent, InputState, Textarea, TextareaState},
        native_menu::NativeMenu,
        scroll::Scrollbar,
        select::{SearchableVec, Select, SelectEvent, SelectState},
        switch::Switch,
    },
    prelude::FluentBuilder,
    *,
};
use std::{rc::Rc, time::Duration};

const MAX_TOC_ENTRIES: usize = 60;
const GAMMA_STEP_PCT: u16 = 5;

const SPLIT_MODES: [(&str, &str, SplitMode); 4] = [
    ("book-win-split-size", "3.5 GB", SplitMode::MaxSizeMb(3500)),
    ("book-win-split-pages", "200 pp", SplitMode::MaxPages(200)),
    ("book-win-split-2", "2 parts", SplitMode::Parts(2)),
    ("book-win-split-3", "3 parts", SplitMode::Parts(3)),
];

fn truncate_message(text: &str, max_chars: usize) -> String {
    let mut chars = text.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}

fn resolved_book_title(title: &str) -> String {
    if title.trim().is_empty() {
        "Book details".to_owned()
    } else {
        title.to_owned()
    }
}

fn extra_metadata_count(book: &Book) -> usize {
    usize::from(!book.description.trim().is_empty())
        + usize::from(!book.publisher.trim().is_empty())
        + usize::from(!book.pub_date.trim().is_empty())
        + usize::from(!book.language.trim().is_empty())
        + usize::from(!book.tags.is_empty())
        + usize::from(!book.sort_title.trim().is_empty())
        + usize::from(!book.author_sort.trim().is_empty())
}

fn has_extra_metadata(book: &Book) -> bool {
    extra_metadata_count(book) > 0
}

fn parse_tags(raw: &str) -> Vec<String> {
    let mut tags: Vec<String> = Vec::new();
    for part in raw.split(',') {
        let trimmed = part.trim();
        if !trimmed.is_empty()
            && !tags
                .iter()
                .any(|existing| existing.eq_ignore_ascii_case(trimmed))
        {
            tags.push(trimmed.to_owned());
        }
    }
    tags
}

fn snapshot_has_extension(snap: &BookDetailsSnapshot, ext: &str) -> bool {
    if !snap.source_ext.is_empty() {
        snap.source_ext.eq_ignore_ascii_case(ext)
    } else {
        snap.book
            .source
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case(ext))
    }
}

fn spread_mode_label(mode: SpreadMode) -> &'static str {
    match mode {
        SpreadMode::Keep => "Keep",
        SpreadMode::Split => "Split",
        SpreadMode::Rotate => "Rotate",
    }
}

#[derive(Clone, Debug, Default)]
pub struct BookMetadataEdit {
    pub title: String,
    pub author: String,
    pub series: String,
    pub series_index: String,
    pub isbn: String,
    pub asin: String,
    pub description: String,
    pub publisher: String,
    pub pub_date: String,
    pub language: String,
    pub tags: Vec<String>,
    pub sort_title: String,
    pub author_sort: String,
}

#[derive(Clone)]
pub struct BookDetailsSnapshot {
    pub book: Book,
    pub source_ext: String,
    pub is_active: bool,
    pub any_active: bool,
    pub engine_ready: bool,
    pub settings: Settings,
    pub detected_model: Option<KindleModel>,
    pub toc: Vec<TocEntry>,
    pub toc_loaded: bool,
    pub toc_loading: bool,
}

type PillAction = Box<dyn Fn(&mut BookDetailsWindow, &mut Context<BookDetailsWindow>)>;

struct BoolOverrideSpec {
    ids: [&'static str; 3],
    title: &'static str,
    description: Option<&'static str>,
    global_val: bool,
    current: Option<bool>,
    last: bool,
    setter: fn(&mut BookOverrides, Option<bool>),
}

pub struct BookDetailsWindow {
    parent: WeakEntity<KindleThing>,
    pub book_id: String,
    snapshot: BookDetailsSnapshot,
    syncing_inputs: bool,
    metadata_dirty: bool,
    save_gen: u64,
    last_window_title: String,
    more_meta_open: bool,
    overrides_open: bool,
    toc_open: bool,
    title_bar_view: Entity<CachedWindowTitleBar>,
    title_input: Entity<InputState>,
    author_input: Entity<InputState>,
    series_input: Entity<InputState>,
    series_index_input: Entity<InputState>,
    isbn_input: Entity<InputState>,
    asin_input: Entity<InputState>,
    description_textarea: Entity<TextareaState>,
    publisher_input: Entity<InputState>,
    pub_date_input: Entity<InputState>,
    language_select: Entity<SelectState<SearchableVec<BookLanguageItem>>>,
    override_model_select: Entity<SelectState<SearchableVec<OverrideKindleModelItem>>>,
    tags_input: Entity<InputState>,
    sort_title_input: Entity<InputState>,
    author_sort_input: Entity<InputState>,
    cover_view: Entity<CachedBookCoverView>,
    scroll_handle: ScrollHandle,
    focus: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl BookDetailsWindow {
    pub fn new(
        parent: WeakEntity<KindleThing>,
        snapshot: BookDetailsSnapshot,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        appearance::apply_system(window, cx);
        let book = &snapshot.book;
        let initial_title = resolved_book_title(&book.title);
        let more_meta_open = has_extra_metadata(book);
        let overrides_open = !book.overrides.is_empty();
        let toc_open = snapshot.toc_loaded && !snapshot.toc.is_empty();

        let weak_close_bar = cx.entity().downgrade();
        let title_bar_view = cx.new(|_| {
            CachedWindowTitleBar::new(
                initial_title.clone(),
                Some(Rc::new(move |window, cx| {
                    let _ = weak_close_bar.update(cx, |this, cx| {
                        this.flush_on_close(window, cx);
                        this.clear_resources(cx);
                        this.notify_parent_closed(cx);
                    });
                    window.remove_window();
                })),
            )
        });

        let title_input = cx.new(|cx| {
            let mut s = InputState::new(window, cx).placeholder("Book title");
            s.set_value(book.title.clone(), window, cx);
            s
        });
        let author_input = cx.new(|cx| {
            let mut s = InputState::new(window, cx).placeholder("Author (optional)");
            s.set_value(book.author.clone(), window, cx);
            s
        });
        let series_input = cx.new(|cx| {
            let mut s = InputState::new(window, cx).placeholder("Series name (optional)");
            s.set_value(book.series.clone(), window, cx);
            s
        });
        let series_index_input = cx.new(|cx| {
            let mut s = InputState::new(window, cx).placeholder("Vol #");
            s.set_value(book.series_index.clone(), window, cx);
            s
        });
        let isbn_input = cx.new(|cx| {
            let mut s = InputState::new(window, cx).placeholder("ISBN-13 or ISBN-10");
            s.set_value(book.isbn.clone(), window, cx);
            s
        });
        let asin_input = cx.new(|cx| {
            let mut s = InputState::new(window, cx).placeholder("B0… or Amazon URL");
            s.set_value(book.asin.clone(), window, cx);
            s
        });
        let description_textarea = cx.new(|cx| {
            let mut s = TextareaState::new(window, cx)
                .rows(4)
                .placeholder("Book synopsis or description (optional)");
            if !book.description.is_empty() {
                s.set_value(book.description.clone(), window, cx);
            }
            s
        });
        let publisher_input = cx.new(|cx| {
            let mut s = InputState::new(window, cx).placeholder("Publisher (optional)");
            s.set_value(book.publisher.clone(), window, cx);
            s
        });
        let pub_date_input = cx.new(|cx| {
            let mut s = InputState::new(window, cx).placeholder("YYYY-MM-DD");
            s.set_value(book.pub_date.clone(), window, cx);
            s
        });
        let lang_items = BookLanguageItem::catalog_for(&book.language);
        let canonical_lang = canonical_language_code(&book.language);
        let initial_lang_ix = (!canonical_lang.is_empty())
            .then(|| {
                lang_items
                    .iter()
                    .position(|item| item.code.eq_ignore_ascii_case(&canonical_lang))
                    .map(|row| IndexPath::default().row(row))
            })
            .flatten();
        let language_select = cx.new(|cx| {
            SelectState::new(SearchableVec::new(lang_items), initial_lang_ix, window, cx)
                .searchable(true)
        });
        let ovr_model_items = OverrideKindleModelItem::all();
        let initial_ovr_model_ix = ovr_model_items
            .iter()
            .position(|item| item.model == book.overrides.kindle_model)
            .map(|row| IndexPath::default().row(row));
        let override_model_select = cx.new(|cx| {
            SelectState::new(
                SearchableVec::new(ovr_model_items),
                initial_ovr_model_ix,
                window,
                cx,
            )
        });
        let tags_input = cx.new(|cx| {
            let mut s = InputState::new(window, cx).placeholder("sci-fi, classic, manga");
            s.set_value(book.tags.join(", "), window, cx);
            s
        });
        let sort_title_input = cx.new(|cx| {
            let mut s = InputState::new(window, cx).placeholder("e.g. Hobbit, The");
            s.set_value(book.sort_title.clone(), window, cx);
            s
        });
        let author_sort_input = cx.new(|cx| {
            let mut s = InputState::new(window, cx).placeholder("e.g. Tolkien, J. R. R.");
            s.set_value(book.author_sort.clone(), window, cx);
            s
        });

        let cover_view = cx.new(|cx| {
            let mut v = CachedBookCoverView::new();
            v.set_cover(book.cover.clone(), cx);
            v
        });

        let mut subscriptions: Vec<Subscription> = [
            &title_input,
            &author_input,
            &series_input,
            &series_index_input,
            &isbn_input,
            &asin_input,
            &publisher_input,
            &pub_date_input,
            &tags_input,
            &sort_title_input,
            &author_sort_input,
        ]
        .into_iter()
        .map(|input| {
            cx.subscribe_in(input, window, |this, _, event, window, cx| {
                if this.syncing_inputs {
                    return;
                }
                match event {
                    InputEvent::Change => this.save_metadata(false, window, cx),
                    InputEvent::Blur | InputEvent::PressEnter { .. } => {
                        this.save_metadata(true, window, cx)
                    }
                    InputEvent::Focus => {}
                }
            })
        })
        .collect();

        subscriptions.push(cx.subscribe_in(
            &description_textarea,
            window,
            |this, _, event, window, cx| {
                if this.syncing_inputs {
                    return;
                }
                match event {
                    InputEvent::Change => this.save_metadata(false, window, cx),
                    InputEvent::Blur => this.save_metadata(true, window, cx),
                    InputEvent::Focus | InputEvent::PressEnter { .. } => {}
                }
            },
        ));
        subscriptions.push(cx.subscribe_in(
            &language_select,
            window,
            |this, _, event, window, cx| {
                if this.syncing_inputs {
                    return;
                }
                let SelectEvent::Confirm(_) = event;
                this.save_metadata(true, window, cx);
            },
        ));
        subscriptions.push(cx.subscribe_in(
            &override_model_select,
            window,
            |this, _, event, _, cx| {
                if this.syncing_inputs {
                    return;
                }
                if let SelectEvent::Confirm(Some(model)) = event {
                    let chosen = *model;
                    this.update_overrides(cx, |o| o.kindle_model = chosen);
                }
            },
        ));

        let weak_theme = cx.entity().downgrade();
        subscriptions.push(window.observe_window_appearance(move |window, cx| {
            let _ = weak_theme.update(cx, |this, cx| {
                appearance::apply_system(window, cx);
                this.title_bar_view.update(cx, |_, cx| cx.notify());
                this.cover_view.update(cx, |_, cx| cx.notify());
                cx.notify();
            });
        }));

        let weak_close = cx.entity().downgrade();
        window.on_window_should_close(cx, move |window, cx| {
            let _ = weak_close.update(cx, |this, cx| {
                this.flush_on_close(window, cx);
                this.clear_resources(cx);
                this.notify_parent_closed(cx);
            });
            true
        });

        let focus = cx.focus_handle();
        focus.focus(window, cx);

        Self {
            parent,
            book_id: snapshot.book.id.clone(),
            snapshot,
            syncing_inputs: false,
            metadata_dirty: false,
            save_gen: 0,
            last_window_title: initial_title,
            more_meta_open,
            overrides_open,
            toc_open,
            title_bar_view,
            title_input,
            author_input,
            series_input,
            series_index_input,
            isbn_input,
            asin_input,
            description_textarea,
            publisher_input,
            pub_date_input,
            language_select,
            override_model_select,
            tags_input,
            sort_title_input,
            author_sort_input,
            cover_view,
            scroll_handle: ScrollHandle::new(),
            focus,
            _subscriptions: subscriptions,
        }
    }

    fn sync_window_title(&mut self, title: &str, window: &mut Window, cx: &mut Context<Self>) {
        let resolved = resolved_book_title(title);
        if self.last_window_title != resolved {
            self.last_window_title = resolved.clone();
            self.title_bar_view
                .update(cx, |bar, cx| bar.set_title(resolved.clone(), cx));
            window.set_window_title(&resolved);
        }
    }

    pub fn clear_resources(&mut self, cx: &mut Context<Self>) {
        self.save_gen = self.save_gen.wrapping_add(1);
        self.cover_view.update(cx, |v, cx| v.clear(cx));
    }

    fn notify_parent_closed(&self, cx: &mut Context<Self>) {
        let _ = self.parent.update(cx, |app, _| {
            app.on_book_window_closed();
        });
    }

    /// Synchronously extract and clear any unsaved metadata edit for `KindleThing::can_close`
    /// without re-entering the parent entity.
    pub fn take_pending_dirty_edit(&mut self, cx: &App) -> Option<(String, BookMetadataEdit)> {
        if !self.metadata_dirty {
            return None;
        }
        self.metadata_dirty = false;
        self.save_gen = self.save_gen.wrapping_add(1);
        let title = self.title_input.read(cx).value().to_string();
        let author = self.author_input.read(cx).value().to_string();
        let series = self.series_input.read(cx).value().to_string();
        let series_index = self.series_index_input.read(cx).value().to_string();
        let raw_isbn = self.isbn_input.read(cx).value().to_string();
        let isbn = crate::engine::metadata::normalize_isbn(&raw_isbn).unwrap_or(raw_isbn);
        let raw_asin = self.asin_input.read(cx).value().to_string();
        let asin = crate::engine::metadata::normalize_asin(&raw_asin).unwrap_or(raw_asin);
        let description = self.description_textarea.read(cx).value().to_string();
        let publisher = self.publisher_input.read(cx).value().to_string();
        let pub_date = self.pub_date_input.read(cx).value().to_string();
        let language = self
            .language_select
            .read(cx)
            .selected_value()
            .cloned()
            .unwrap_or_default();
        let tags = parse_tags(&self.tags_input.read(cx).value());
        let sort_title = self.sort_title_input.read(cx).value().to_string();
        let author_sort = self.author_sort_input.read(cx).value().to_string();
        Some((
            self.book_id.clone(),
            BookMetadataEdit {
                title,
                author,
                series,
                series_index,
                isbn,
                asin,
                description,
                publisher,
                pub_date,
                language,
                tags,
                sort_title,
                author_sort,
            },
        ))
    }

    fn preserve_dirty_fields(&self, target: &mut Book) {
        target.title = self.snapshot.book.title.clone();
        target.author = self.snapshot.book.author.clone();
        target.series = self.snapshot.book.series.clone();
        target.series_index = self.snapshot.book.series_index.clone();
        target.isbn = self.snapshot.book.isbn.clone();
        target.asin = self.snapshot.book.asin.clone();
        target.description = self.snapshot.book.description.clone();
        target.publisher = self.snapshot.book.publisher.clone();
        target.pub_date = self.snapshot.book.pub_date.clone();
        target.language = self.snapshot.book.language.clone();
        target.tags = self.snapshot.book.tags.clone();
        target.sort_title = self.snapshot.book.sort_title.clone();
        target.author_sort = self.snapshot.book.author_sort.clone();
    }

    pub fn load_book(
        &mut self,
        mut snapshot: BookDetailsSnapshot,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let switching = self.book_id != snapshot.book.id;
        if switching {
            self.flush_on_close(window, cx);
            self.book_id = snapshot.book.id.clone();
            self.metadata_dirty = false;
            self.save_gen = self.save_gen.wrapping_add(1);
            self.more_meta_open = has_extra_metadata(&snapshot.book);
            self.overrides_open = !snapshot.book.overrides.is_empty();
            self.toc_open = snapshot.toc_loaded && !snapshot.toc.is_empty();
            super::window_vlist::scroll_handle_to_top(&self.scroll_handle);
        } else if self.metadata_dirty {
            self.preserve_dirty_fields(&mut snapshot.book);
        }
        let keep_inputs = !switching && self.metadata_dirty;
        self.snapshot = snapshot;
        let book = self.snapshot.book.clone();
        if !keep_inputs {
            self.sync_fields_from_book(&book, window, cx);
        } else {
            self.cover_view
                .update(cx, |v, cx| v.set_cover(book.cover.clone(), cx));
        }
        self.sync_window_title(&book.title, window, cx);
        cx.notify();
    }

    pub fn sync_from_parent(
        &mut self,
        snapshot: Option<BookDetailsSnapshot>,
        sync_inputs: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(mut snapshot) = snapshot else {
            self.metadata_dirty = false;
            self.clear_resources(cx);
            self.notify_parent_closed(cx);
            window.remove_window();
            return;
        };
        let was_toc_loaded = self.snapshot.toc_loaded;
        let had_extra_meta = has_extra_metadata(&self.snapshot.book);
        if !sync_inputs && self.metadata_dirty {
            self.preserve_dirty_fields(&mut snapshot.book);
        }
        self.snapshot = snapshot;
        let book = self.snapshot.book.clone();
        if !was_toc_loaded && self.snapshot.toc_loaded {
            self.toc_open = true;
        }
        self.cover_view
            .update(cx, |v, cx| v.set_cover(book.cover.clone(), cx));
        if sync_inputs {
            self.save_gen = self.save_gen.wrapping_add(1);
            self.metadata_dirty = false;
            self.sync_fields_from_book(&book, window, cx);
            if !had_extra_meta && has_extra_metadata(&book) {
                self.more_meta_open = true;
            }
        } else {
            self.sync_override_model_select(book.overrides.kindle_model, window, cx);
        }
        self.sync_window_title(&book.title, window, cx);
        cx.notify();
    }

    pub fn sync_lookup_fields(
        &mut self,
        snapshot: Option<BookDetailsSnapshot>,
        author: Option<String>,
        isbn: Option<String>,
        asin: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(snap) = snapshot {
            let cover = snap.book.cover.clone();
            self.snapshot = snap;
            self.cover_view.update(cx, |v, cx| v.set_cover(cover, cx));
        }
        self.syncing_inputs = true;
        if let Some(val) = author {
            self.author_input
                .update(cx, |input, cx| input.set_value(val, window, cx));
        }
        if let Some(val) = isbn {
            self.isbn_input
                .update(cx, |input, cx| input.set_value(val, window, cx));
        }
        if let Some(val) = asin {
            self.asin_input
                .update(cx, |input, cx| input.set_value(val, window, cx));
        }
        self.syncing_inputs = false;
        cx.notify();
    }

    fn sync_override_model_select(
        &mut self,
        model: Option<KindleModel>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let prev_sync = self.syncing_inputs;
        self.syncing_inputs = true;
        self.override_model_select
            .update(cx, |sel, cx| sel.set_selected_value(&model, window, cx));
        self.syncing_inputs = prev_sync;
    }

    fn sync_fields_from_book(&mut self, book: &Book, window: &mut Window, cx: &mut Context<Self>) {
        self.syncing_inputs = true;
        self.title_input
            .update(cx, |i, cx| i.set_value(book.title.clone(), window, cx));
        self.author_input
            .update(cx, |i, cx| i.set_value(book.author.clone(), window, cx));
        self.series_input
            .update(cx, |i, cx| i.set_value(book.series.clone(), window, cx));
        self.series_index_input.update(cx, |i, cx| {
            i.set_value(book.series_index.clone(), window, cx)
        });
        self.isbn_input
            .update(cx, |i, cx| i.set_value(book.isbn.clone(), window, cx));
        self.asin_input
            .update(cx, |i, cx| i.set_value(book.asin.clone(), window, cx));
        self.description_textarea.update(cx, |e, cx| {
            e.set_value(book.description.clone(), window, cx)
        });
        self.publisher_input
            .update(cx, |i, cx| i.set_value(book.publisher.clone(), window, cx));
        self.pub_date_input
            .update(cx, |i, cx| i.set_value(book.pub_date.clone(), window, cx));
        let lang_items = BookLanguageItem::catalog_for(&book.language);
        let canonical_lang = canonical_language_code(&book.language);
        self.language_select.update(cx, |sel, cx| {
            sel.set_items(SearchableVec::new(lang_items), window, cx);
            if canonical_lang.is_empty() {
                sel.set_selected_index(None, window, cx);
            } else {
                sel.set_selected_value(&canonical_lang, window, cx);
            }
        });
        let ovr_model = book.overrides.kindle_model;
        self.override_model_select
            .update(cx, |sel, cx| sel.set_selected_value(&ovr_model, window, cx));
        self.tags_input
            .update(cx, |i, cx| i.set_value(book.tags.join(", "), window, cx));
        self.sort_title_input
            .update(cx, |i, cx| i.set_value(book.sort_title.clone(), window, cx));
        self.author_sort_input.update(cx, |i, cx| {
            i.set_value(book.author_sort.clone(), window, cx)
        });
        self.syncing_inputs = false;
        self.cover_view
            .update(cx, |v, cx| v.set_cover(book.cover.clone(), cx));
    }

    pub(super) fn flush_on_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.metadata_dirty {
            self.save_metadata(true, window, cx);
        }
    }

    fn save_metadata(&mut self, persist_now: bool, window: &mut Window, cx: &mut Context<Self>) {
        let title = self.title_input.read(cx).value().to_string();
        let author = self.author_input.read(cx).value().to_string();
        let series = self.series_input.read(cx).value().to_string();
        let series_index = self.series_index_input.read(cx).value().to_string();
        let mut isbn = self.isbn_input.read(cx).value().to_string();
        let mut asin = self.asin_input.read(cx).value().to_string();
        let description = self.description_textarea.read(cx).value().to_string();
        let publisher = self.publisher_input.read(cx).value().to_string();
        let pub_date = self.pub_date_input.read(cx).value().to_string();
        let language = self
            .language_select
            .read(cx)
            .selected_value()
            .cloned()
            .unwrap_or_default();
        let tags = parse_tags(&self.tags_input.read(cx).value());
        let mut sort_title = self.sort_title_input.read(cx).value().to_string();
        let mut author_sort = self.author_sort_input.read(cx).value().to_string();

        let old_title = &self.snapshot.book.title;
        let old_sort_title = &self.snapshot.book.sort_title;
        if title != *old_title
            && sort_title == *old_sort_title
            && crate::engine::metadata::is_default_sort_title(old_title, old_sort_title)
        {
            let next_sort = crate::engine::metadata::compute_sort_title(&title);
            if next_sort != sort_title {
                sort_title = next_sort.clone();
                self.syncing_inputs = true;
                self.sort_title_input
                    .update(cx, |input, cx| input.set_value(next_sort, window, cx));
                self.syncing_inputs = false;
            }
        }
        let old_author = &self.snapshot.book.author;
        let old_author_sort = &self.snapshot.book.author_sort;
        if author != *old_author
            && author_sort == *old_author_sort
            && (old_author_sort.trim().is_empty()
                || old_author_sort.trim().eq_ignore_ascii_case(
                    &crate::engine::metadata::compute_author_sort(old_author),
                )
                || old_author_sort
                    .trim()
                    .eq_ignore_ascii_case(old_author.trim()))
        {
            let next_author_sort = crate::engine::metadata::compute_author_sort(&author);
            if next_author_sort != author_sort {
                author_sort = next_author_sort.clone();
                self.syncing_inputs = true;
                self.author_sort_input.update(cx, |input, cx| {
                    input.set_value(next_author_sort, window, cx)
                });
                self.syncing_inputs = false;
            }
        }

        if persist_now {
            self.syncing_inputs = true;
            if let Some(norm_isbn) = crate::engine::metadata::normalize_isbn(&isbn)
                && norm_isbn != isbn
            {
                isbn = norm_isbn.clone();
                self.isbn_input
                    .update(cx, |input, cx| input.set_value(norm_isbn, window, cx));
            }
            if let Some(norm_asin) = crate::engine::metadata::normalize_asin(&asin)
                && norm_asin != asin
            {
                asin = norm_asin.clone();
                self.asin_input
                    .update(cx, |input, cx| input.set_value(norm_asin, window, cx));
            }
            self.syncing_inputs = false;
        }

        let prev_is_ebok = self.snapshot.book.is_ebok();
        let prev_asin_invalid = !self.snapshot.book.asin.trim().is_empty() && !prev_is_ebok;
        let prev_can_autofill = !self.snapshot.book.title.trim().is_empty()
            || !self.snapshot.book.author.trim().is_empty();

        let edit = BookMetadataEdit {
            title: title.clone(),
            author: author.clone(),
            series: series.clone(),
            series_index: series_index.clone(),
            isbn: isbn.clone(),
            asin: asin.clone(),
            description: description.clone(),
            publisher: publisher.clone(),
            pub_date: pub_date.clone(),
            language: language.clone(),
            tags: tags.clone(),
            sort_title: sort_title.clone(),
            author_sort: author_sort.clone(),
        };

        // Keep local snapshot fields up to date immediately so derived UI
        // (EBOK badge, Amazon link, sort auto-fill state) updates without reading parent.
        self.snapshot.book.title = title;
        self.snapshot.book.author = author;
        self.snapshot.book.series = series;
        self.snapshot.book.series_index = series_index;
        self.snapshot.book.isbn = isbn;
        self.snapshot.book.asin = asin;
        self.snapshot.book.description = description;
        self.snapshot.book.publisher = publisher;
        self.snapshot.book.pub_date = pub_date;
        self.snapshot.book.language = language;
        self.snapshot.book.tags = tags;
        self.snapshot.book.sort_title = sort_title;
        self.snapshot.book.author_sort = author_sort;

        let next_is_ebok = self.snapshot.book.is_ebok();
        let next_asin_invalid = !self.snapshot.book.asin.trim().is_empty() && !next_is_ebok;
        let next_can_autofill = !self.snapshot.book.title.trim().is_empty()
            || !self.snapshot.book.author.trim().is_empty();

        self.sync_window_title(&edit.title, window, cx);
        self.save_gen = self.save_gen.wrapping_add(1);
        let save_gen = self.save_gen;

        if persist_now {
            let book_id = self.book_id.clone();
            let _ = self.parent.update(cx, |app, cx| {
                app.apply_book_metadata_edit_full(&book_id, edit, true, cx);
            });
            self.metadata_dirty = false;
            cx.notify();
        } else {
            self.metadata_dirty = true;
            // Debounce syncing to parent KindleThing while typing so keystrokes stay
            // locked at 120fps without redrawing both windows on every character.
            cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(180))
                    .await;
                let _ = this.update(cx, |win, cx| {
                    if win.save_gen != save_gen || !win.metadata_dirty {
                        return;
                    }
                    let book_id = win.book_id.clone();
                    let _ = win.parent.update(cx, |app, cx| {
                        app.apply_book_metadata_edit_full(&book_id, edit, false, cx);
                    });
                });
            })
            .detach();
            // Only re-render BookDetailsWindow itself when derived controls change;
            // InputState / EditorState already paint typed characters on their own entities.
            if prev_is_ebok != next_is_ebok
                || prev_asin_invalid != next_asin_invalid
                || prev_can_autofill != next_can_autofill
            {
                cx.notify();
            }
        }
    }

    fn auto_fill_sorts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let title = self.title_input.read(cx).value().to_string();
        let author = self.author_input.read(cx).value().to_string();
        let next_sort_title = crate::engine::metadata::compute_sort_title(&title);
        let next_author_sort = crate::engine::metadata::compute_author_sort(&author);
        self.syncing_inputs = true;
        self.sort_title_input
            .update(cx, |i, cx| i.set_value(next_sort_title, window, cx));
        self.author_sort_input
            .update(cx, |i, cx| i.set_value(next_author_sort, window, cx));
        self.syncing_inputs = false;
        self.save_metadata(true, window, cx);
    }

    fn update_overrides(
        &mut self,
        cx: &mut Context<Self>,
        mutate: impl FnOnce(&mut BookOverrides),
    ) {
        let mut next = self.snapshot.book.overrides.clone();
        mutate(&mut next);
        if next == self.snapshot.book.overrides {
            return;
        }
        if next.pdf_mode != self.snapshot.book.overrides.pdf_mode {
            next.pdf_reflow = None;
        }
        self.snapshot.book.overrides = next.clone();
        if snapshot_has_extension(&self.snapshot, "pdf") {
            let effective = self
                .snapshot
                .book
                .effective_pdf_mode(&self.snapshot.settings);
            self.snapshot.book.kind = if effective == PdfMode::Comic {
                "comic".into()
            } else {
                "book".into()
            };
            if effective != PdfMode::Comic {
                self.snapshot.book.direction = "ltr".into();
            }
        }
        let book_id = self.book_id.clone();
        let _ = self.parent.update(cx, |app, cx| {
            app.update_book_overrides(&book_id, next, cx);
        });
        cx.notify();
    }

    fn set_pdf_mode(&mut self, mode: Option<PdfMode>, cx: &mut Context<Self>) {
        if !snapshot_has_extension(&self.snapshot, "pdf") {
            return;
        }
        let prev_mode = self.snapshot.book.overrides.pdf_mode;
        let prev_reflow = self.snapshot.book.overrides.pdf_reflow;
        self.snapshot.book.overrides.pdf_mode = mode;
        self.snapshot.book.overrides.pdf_reflow = None;
        let effective = self
            .snapshot
            .book
            .effective_pdf_mode(&self.snapshot.settings);
        let next_kind = if effective == PdfMode::Comic {
            "comic"
        } else {
            "book"
        };
        let kind_changed = self.snapshot.book.kind != next_kind;
        if prev_mode == mode && prev_reflow.is_none() && !kind_changed {
            return;
        }
        self.snapshot.book.kind = next_kind.into();
        if effective != PdfMode::Comic {
            self.snapshot.book.direction = "ltr".into();
        }
        let book_id = self.book_id.clone();
        let _ = self.parent.update(cx, |app, cx| {
            app.set_book_pdf_mode(&book_id, mode, cx);
        });
        cx.notify();
    }

    fn set_comic_trim(
        &mut self,
        trim_leading: usize,
        trim_trailing: usize,
        cx: &mut Context<Self>,
    ) {
        let pages = self.snapshot.book.pages;
        let (lead, trail) = if pages > 0 {
            let max_total = pages.saturating_sub(1);
            let lead = trim_leading.min(max_total);
            let trail = trim_trailing.min(max_total.saturating_sub(lead));
            (lead, trail)
        } else {
            (trim_leading, trim_trailing)
        };
        if self.snapshot.book.trim_leading_pages == lead
            && self.snapshot.book.trim_trailing_pages == trail
        {
            return;
        }
        self.snapshot.book.trim_leading_pages = lead;
        self.snapshot.book.trim_trailing_pages = trail;
        let book_id = self.book_id.clone();
        let _ = self.parent.update(cx, |app, cx| {
            app.set_book_comic_trim(&book_id, lead, trail, cx);
        });
        cx.notify();
    }

    fn show_preset_menu(
        &self,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.focus.focus(window, cx);
        let book_id = self.book_id.clone();
        let current_preset_id = self.snapshot.book.typography_preset_id.as_deref();
        let presets = &self.snapshot.settings.typography_presets;
        let mut menu = NativeMenu::new().menu_with_check(
            "None (Publisher defaults)",
            current_preset_id.is_none(),
            Box::new(AssignBookPresetAction {
                book_id: book_id.clone(),
                preset_id: None,
            }),
        );
        if !presets.is_empty() {
            menu = menu.separator();
            for preset in presets {
                let checked = current_preset_id == Some(preset.id.as_str());
                menu = menu.menu_with_check(
                    preset.name.clone(),
                    checked,
                    Box::new(AssignBookPresetAction {
                        book_id: book_id.clone(),
                        preset_id: Some(preset.id.clone()),
                    }),
                );
            }
        }
        menu = menu.separator().menu_with_icon(
            "New preset…",
            Icon::new(I::Plus),
            Box::new(OpenNewPresetAction {
                assign_to_book_id: Some(book_id),
            }),
        );
        menu.show(position, window, cx);
    }

    fn render_pill(
        id: &'static str,
        label: &'static str,
        selected: bool,
        editable: bool,
        on_click: PillAction,
        cx: &Context<Self>,
    ) -> AnyElement {
        let colors = cx.theme().colors;
        div()
            .id(id)
            .h(px(26.))
            .px_2p5()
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
            .on_click(cx.listener(move |this, _, _, cx| {
                if editable {
                    on_click(this, cx);
                }
            }))
            .child(label)
            .into_any_element()
    }

    fn render_bool_override_row(
        spec: BoolOverrideSpec,
        editable: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let colors = cx.theme().colors;
        let setter = spec.setter;
        let global_text = if spec.global_val {
            "Default: On"
        } else {
            "Default: Off"
        };
        let pills = [
            Self::render_pill(
                spec.ids[0],
                "Default",
                spec.current.is_none(),
                editable,
                Box::new(move |this, cx| this.update_overrides(cx, |o| setter(o, None))),
                cx,
            ),
            Self::render_pill(
                spec.ids[1],
                "On",
                spec.current == Some(true),
                editable,
                Box::new(move |this, cx| this.update_overrides(cx, |o| setter(o, Some(true)))),
                cx,
            ),
            Self::render_pill(
                spec.ids[2],
                "Off",
                spec.current == Some(false),
                editable,
                Box::new(move |this, cx| this.update_overrides(cx, |o| setter(o, Some(false)))),
                cx,
            ),
        ];

        div()
            .px_4()
            .py_2p5()
            .when(!spec.last, |el| el.border_b_1().border_color(colors.border))
            .flex()
            .items_center()
            .justify_between()
            .gap_3()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap_0p5()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .truncate()
                                    .child(spec.title),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(colors.muted_foreground)
                                    .flex_shrink_0()
                                    .child(global_text),
                            ),
                    )
                    .when_some(spec.description, |col, desc| {
                        col.child(
                            div()
                                .text_xs()
                                .text_color(colors.muted_foreground)
                                .truncate()
                                .child(desc),
                        )
                    }),
            )
            .child(SegmentedGroup::new(pills))
            .into_any_element()
    }

    fn render_metadata_section(&self, editable: bool, cx: &Context<Self>) -> AnyElement {
        let colors = cx.theme().colors;
        let snap = &self.snapshot;
        let book = &snap.book;
        let engine_ready = snap.engine_ready;
        let book_id = book.id.clone();
        let is_ebok = book.is_ebok();
        let invalid_asin = !book.asin.trim().is_empty() && !is_ebok;
        let lookup_pending = book.lookup_pending;
        let has_custom = book.custom_cover.is_some();
        let has_cover = book.cover.is_some();
        let extra_count = extra_metadata_count(book);
        let can_autofill = !book.title.trim().is_empty() || !book.author.trim().is_empty();

        let field_label = |text: &'static str| {
            div()
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(colors.muted_foreground)
                .child(text)
        };

        let readonly_value = |value: &str| {
            div().text_sm().child(if value.is_empty() {
                "—".to_owned()
            } else {
                value.to_owned()
            })
        };

        let paste_tooltip = if cfg!(target_os = "macos") {
            "Paste cover image from clipboard (⌘V)"
        } else {
            "Paste cover image from clipboard (Ctrl+V)"
        };

        let cover_col = {
            let id_box = book_id.clone();
            let id_pick = book_id.clone();
            let id_paste = book_id.clone();
            let id_reset = book_id.clone();
            let id_gallery = book_id.clone();
            let id_crop = book_id.clone();

            div()
                .flex_shrink_0()
                .min_w(px(152.))
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_2()
                .child(
                    div()
                        .id("book-win-cover-box")
                        .rounded_md()
                        .border_1()
                        .border_color(colors.border)
                        .overflow_hidden()
                        .when(editable, |el| {
                            el.cursor_pointer()
                                .hover(move |s| s.border_color(colors.ring))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    let id = id_box.clone();
                                    let _ = this.parent.update(cx, |app, cx| {
                                        app.pick_custom_cover_for_book(id, window, cx);
                                    });
                                }))
                        })
                        .child(
                            self.cover_view
                                .clone()
                                .cached(CachedBookCoverView::cache_style()),
                        ),
                )
                .when(editable, |view| {
                    view.child(
                        div()
                            .flex()
                            .items_center()
                            .justify_center()
                            .gap_1()
                            .child(
                                Button::new("book-win-pick-cover")
                                    .outline()
                                    .small()
                                    .compact()
                                    .label("Replace")
                                    .tooltip("Choose custom cover image")
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        let id = id_pick.clone();
                                        let _ = this.parent.update(cx, |app, cx| {
                                            app.pick_custom_cover_for_book(id, window, cx);
                                        });
                                    })),
                            )
                            .child(
                                Button::new("book-win-paste-cover")
                                    .outline()
                                    .small()
                                    .compact()
                                    .icon(I::Clipboard)
                                    .label("Paste")
                                    .tooltip(paste_tooltip)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        let id = id_paste.clone();
                                        let _ = this.parent.update(cx, |app, cx| {
                                            app.paste_cover_for_book(&id, cx);
                                        });
                                    })),
                            )
                            .when(has_custom, |row| {
                                row.child(
                                    Button::new("book-win-reset-cover")
                                        .ghost()
                                        .small()
                                        .compact()
                                        .icon(I::X)
                                        .tooltip("Reset custom cover")
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            let id = id_reset.clone();
                                            let _ = this.parent.update(cx, |app, cx| {
                                                app.clear_custom_cover_for_book(&id, cx);
                                            });
                                        })),
                                )
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_center()
                            .gap_1()
                            .child(
                                Button::new("book-win-cover-gallery")
                                    .outline()
                                    .small()
                                    .compact()
                                    .icon(I::Image)
                                    .label("Gallery")
                                    .tooltip("Browse online covers for this book")
                                    .disabled(!engine_ready)
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        if this.metadata_dirty {
                                            this.save_metadata(true, window, cx);
                                        }
                                        let id = id_gallery.clone();
                                        let _ = this.parent.update(cx, |app, cx| {
                                            app.open_metadata_match_modal(&id, true, cx);
                                        });
                                    })),
                            )
                            .when(has_cover, |row| {
                                row.child(
                                    Button::new("book-win-crop-cover")
                                        .outline()
                                        .small()
                                        .compact()
                                        .icon(I::Crop)
                                        .label("Crop 2:3")
                                        .tooltip("Center-crop cover to Kindle 2:3 aspect ratio")
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            let id = id_crop.clone();
                                            let _ = this.parent.update(cx, |app, cx| {
                                                app.crop_book_cover_to_kindle(&id, cx);
                                            });
                                        })),
                                )
                            }),
                    )
                })
        };

        let more_meta_summary = if extra_count > 0 {
            format!("{extra_count} set")
        } else {
            "Description, publisher, tags, sorting".to_owned()
        };

        let tags_display = book.tags.join(", ");

        SectionCard::new(
            "Metadata",
            div()
                .rounded_lg()
                .border_1()
                .border_color(colors.border)
                .bg(colors.background)
                .flex()
                .flex_col()
                .child(
                    div()
                        .p_4()
                        .flex()
                        .items_center()
                        .gap_5()
                        .child(cover_col)
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap_3()
                                .child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .gap_1()
                                        .child(field_label("Title"))
                                        .child(if editable {
                                            Input::new(&self.title_input).into_any_element()
                                        } else {
                                            readonly_value(&book.title).into_any_element()
                                        }),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .gap_1()
                                        .child(field_label("Author"))
                                        .child(if editable {
                                            Input::new(&self.author_input).into_any_element()
                                        } else {
                                            readonly_value(&book.author).into_any_element()
                                        }),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .gap_3()
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .flex()
                                                .flex_col()
                                                .gap_1()
                                                .child(field_label("Series"))
                                                .child(if editable {
                                                    Input::new(&self.series_input)
                                                        .into_any_element()
                                                } else {
                                                    readonly_value(&book.series).into_any_element()
                                                }),
                                        )
                                        .child(
                                            div()
                                                .w(px(76.))
                                                .flex_shrink_0()
                                                .flex()
                                                .flex_col()
                                                .gap_1()
                                                .child(field_label("Vol #"))
                                                .child(if editable {
                                                    Input::new(&self.series_index_input)
                                                        .into_any_element()
                                                } else {
                                                    readonly_value(&book.series_index)
                                                        .into_any_element()
                                                }),
                                        ),
                                ),
                        ),
                )
                .child(
                    div()
                        .border_t_1()
                        .border_color(colors.border)
                        .p_4()
                        .flex()
                        .flex_col()
                        .gap_3()
                        .child(
                            div()
                                .flex()
                                .gap_3()
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .flex()
                                        .flex_col()
                                        .gap_1()
                                        .child(field_label("ISBN"))
                                        .child(if editable {
                                            Input::new(&self.isbn_input).into_any_element()
                                        } else {
                                            readonly_value(&book.isbn).into_any_element()
                                        }),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .flex()
                                        .flex_col()
                                        .gap_1()
                                        .child(
                                            div()
                                                .flex()
                                                .items_center()
                                                .justify_between()
                                                .gap_2()
                                                .child(field_label("ASIN"))
                                                .child(
                                                    div()
                                                        .text_xs()
                                                        .text_color(if lookup_pending {
                                                            colors.muted_foreground
                                                        } else if is_ebok {
                                                            colors.success
                                                        } else if invalid_asin {
                                                            colors.warning
                                                        } else {
                                                            colors.muted_foreground
                                                        })
                                                        .child(if lookup_pending {
                                                            "Looking up…"
                                                        } else if is_ebok {
                                                            "Book · EBOK"
                                                        } else if invalid_asin {
                                                            "Need Kindle B… ASIN"
                                                        } else {
                                                            "Doc · PDOC"
                                                        }),
                                                ),
                                        )
                                        .child(if editable {
                                            Input::new(&self.asin_input).into_any_element()
                                        } else {
                                            readonly_value(&book.asin).into_any_element()
                                        }),
                                ),
                        )
                        .when(editable, |sec| {
                            let id_match = book_id.clone();
                            let id_lookup = book_id.clone();
                            let id_sidecar = book_id.clone();
                            sec.child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        Button::new("book-win-match-meta")
                                            .outline()
                                            .small()
                                            .icon(I::Sparkles)
                                            .label("Match Metadata…")
                                            .tooltip("Search online sources to match metadata and covers")
                                            .disabled(!engine_ready)
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                if this.metadata_dirty {
                                                    this.save_metadata(true, window, cx);
                                                }
                                                let id = id_match.clone();
                                                let _ = this.parent.update(cx, |app, cx| {
                                                    app.open_metadata_match_modal(&id, false, cx);
                                                });
                                            })),
                                    )
                                    .child(
                                        Button::new("book-win-lookup")
                                            .outline()
                                            .small()
                                            .label(if lookup_pending {
                                                "Looking up…"
                                            } else {
                                                "Quick Lookup"
                                            })
                                            .disabled(lookup_pending || !engine_ready)
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                if this.metadata_dirty {
                                                    this.save_metadata(true, window, cx);
                                                }
                                                let id = id_lookup.clone();
                                                let _ = this.parent.update(cx, |app, cx| {
                                                    app.lookup_book_metadata(&id, cx);
                                                });
                                            })),
                                    )
                                    .child(
                                        Button::new("book-win-save-sidecar")
                                            .outline()
                                            .small()
                                            .icon(I::Save)
                                            .label("Save Sidecar")
                                            .tooltip(
                                                "Write metadata to ComicInfo.xml or metadata.opf next to source",
                                            )
                                            .disabled(!engine_ready)
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                if this.metadata_dirty {
                                                    this.save_metadata(true, window, cx);
                                                }
                                                let id = id_sidecar.clone();
                                                let _ = this.parent.update(cx, |app, cx| {
                                                    app.write_metadata_sidecar(&id, cx);
                                                });
                                            })),
                                    )
                                    .child(
                                        Button::new("book-win-amazon")
                                            .ghost()
                                            .small()
                                            .label("Find on Amazon")
                                            .on_click(cx.listener(|this, _, _, _| {
                                                let b = &this.snapshot.book;
                                                let url =
                                                    crate::engine::metadata::amazon_search_url(
                                                        &b.title, &b.author, &b.isbn,
                                                    );
                                                crate::platform::open_url(&url);
                                            })),
                                    ),
                            )
                        }),
                )
                .child(
                    div()
                        .border_t_1()
                        .border_color(colors.border)
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .id("book-win-more-meta-toggle")
                                .px_4()
                                .py_2p5()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .cursor_pointer()
                                .hover(move |s| s.bg(colors.secondary_hover))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.more_meta_open = !this.more_meta_open;
                                    cx.notify();
                                }))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_1p5()
                                        .child(
                                            Icon::new(if self.more_meta_open {
                                                I::ChevronDown
                                            } else {
                                                I::ChevronRight
                                            })
                                            .size_3p5()
                                            .text_color(colors.muted_foreground),
                                        )
                                        .child(
                                            div()
                                                .text_xs()
                                                .font_weight(FontWeight::MEDIUM)
                                                .child("More metadata"),
                                        ),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(colors.muted_foreground)
                                        .child(more_meta_summary),
                                ),
                        )
                        .when(self.more_meta_open, |sec| {
                            sec.child(
                                div()
                                    .px_4()
                                    .pb_4()
                                    .pt_1()
                                    .flex()
                                    .flex_col()
                                    .gap_3()
                                    .child(
                                        div()
                                            .flex()
                                            .flex_col()
                                            .gap_1()
                                            .child(field_label("Description / Synopsis"))
                                            .child(if editable {
                                                Textarea::new(&self.description_textarea)
                                                    .h(px(92.))
                                                    .w_full()
                                                    .bordered(true)
                                                    .aria_label("Description")
                                                    .into_any_element()
                                            } else {
                                                div()
                                                    .rounded_md()
                                                    .border_1()
                                                    .border_color(colors.border)
                                                    .bg(colors.secondary)
                                                    .p_2p5()
                                                    .text_xs()
                                                    .text_color(colors.muted_foreground)
                                                    .child(if book.description.trim().is_empty() {
                                                        "—".to_owned()
                                                    } else {
                                                        truncate_message(
                                                            book.description.trim(),
                                                            480,
                                                        )
                                                    })
                                                    .into_any_element()
                                            }),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .gap_3()
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .flex()
                                                    .flex_col()
                                                    .gap_1()
                                                    .child(field_label("Publisher"))
                                                    .child(if editable {
                                                        Input::new(&self.publisher_input)
                                                            .into_any_element()
                                                    } else {
                                                        readonly_value(&book.publisher)
                                                            .into_any_element()
                                                    }),
                                            )
                                            .child(
                                                div()
                                                    .w(px(148.))
                                                    .flex_shrink_0()
                                                    .flex()
                                                    .flex_col()
                                                    .gap_1()
                                                    .child(field_label("Published"))
                                                    .child(if editable {
                                                        Input::new(&self.pub_date_input)
                                                            .into_any_element()
                                                    } else {
                                                        readonly_value(&book.pub_date)
                                                            .into_any_element()
                                                    }),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .gap_3()
                                            .child(
                                                div()
                                                    .w(px(195.))
                                                    .flex_shrink_0()
                                                    .flex()
                                                    .flex_col()
                                                    .gap_1()
                                                    .child(field_label("Language"))
                                                    .child(if editable {
                                                        Select::new(&self.language_select)
                                                            .cleanable(true)
                                                            .placeholder("Select language…")
                                                            .search_placeholder("Search language…")
                                                            .menu_width(px(260.))
                                                            .accessibility_label("Language")
                                                            .into_any_element()
                                                    } else {
                                                        let formatted =
                                                            format_language_display(&book.language);
                                                        readonly_value(&formatted)
                                                            .into_any_element()
                                                    }),
                                            )
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .flex()
                                                    .flex_col()
                                                    .gap_1()
                                                    .child(field_label("Tags"))
                                                    .child(if editable {
                                                        Input::new(&self.tags_input)
                                                            .into_any_element()
                                                    } else {
                                                        readonly_value(&tags_display)
                                                            .into_any_element()
                                                    }),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .flex_col()
                                            .gap_1p5()
                                            .child(
                                                div()
                                                    .flex()
                                                    .gap_3()
                                                    .child(
                                                        div()
                                                            .flex_1()
                                                            .min_w_0()
                                                            .flex()
                                                            .flex_col()
                                                            .gap_1()
                                                            .child(field_label("Sort Title"))
                                                            .child(if editable {
                                                                Input::new(&self.sort_title_input)
                                                                    .into_any_element()
                                                            } else {
                                                                readonly_value(&book.sort_title)
                                                                    .into_any_element()
                                                            }),
                                                    )
                                                    .child(
                                                        div()
                                                            .flex_1()
                                                            .min_w_0()
                                                            .flex()
                                                            .flex_col()
                                                            .gap_1()
                                                            .child(field_label("Author Sort"))
                                                            .child(if editable {
                                                                Input::new(&self.author_sort_input)
                                                                    .into_any_element()
                                                            } else {
                                                                readonly_value(&book.author_sort)
                                                                    .into_any_element()
                                                            }),
                                                    ),
                                            )
                                            .when(editable, |col| {
                                                col.child(
                                                    div()
                                                        .flex()
                                                        .justify_end()
                                                        .child(
                                                            Button::new("book-win-autofill-sorts")
                                                                .ghost()
                                                                .small()
                                                                .label("Auto-fill sorts")
                                                                .tooltip(
                                                                    "Generate sort title and author sort from Title and Author",
                                                                )
                                                                .disabled(!can_autofill)
                                                                .on_click(cx.listener(
                                                                    |this, _, window, cx| {
                                                                        this.auto_fill_sorts(
                                                                            window, cx,
                                                                        );
                                                                    },
                                                                )),
                                                        ),
                                                )
                                            }),
                                    ),
                            )
                        }),
                ),
        )
        .into_any_element()
    }

    fn render_pdf_mode_section(&self, editable: bool, cx: &Context<Self>) -> AnyElement {
        let colors = cx.theme().colors;
        let snap = &self.snapshot;
        let book = &snap.book;
        let overrides = &book.overrides;
        let effective = book.effective_pdf_mode(&snap.settings);

        let is_auto = overrides.pdf_mode.is_none() && overrides.pdf_reflow.is_none();
        let is_comic_mode = overrides.pdf_mode == Some(PdfMode::Comic);
        let is_print_replica = overrides.pdf_mode == Some(PdfMode::PrintReplica)
            || (overrides.pdf_mode.is_none() && overrides.pdf_reflow == Some(false));
        let is_reflow = overrides.pdf_mode == Some(PdfMode::Reflow)
            || (overrides.pdf_mode.is_none() && overrides.pdf_reflow == Some(true));

        let subtitle = if is_auto {
            if book.pdf_detected_comic && snap.settings.auto_detect_pdf_comics {
                "Auto-detected as Comic · switch anytime".to_owned()
            } else if book.pdf_detected_comic {
                format!(
                    "Using global default: {} (comic auto-detect is off)",
                    effective.label()
                )
            } else {
                format!(
                    "Using global default: {} · switch anytime",
                    effective.label()
                )
            }
        } else {
            match effective {
                PdfMode::Comic => {
                    "Treating PDF pages as comic panels with crop, cleanup & preview".to_owned()
                }
                PdfMode::PrintReplica => {
                    "Fixed-layout Print Replica preserving original PDF pages".to_owned()
                }
                PdfMode::Reflow => "Extracting text & chapters into reflowable KFX".to_owned(),
            }
        };

        let pdf_pills = [
            Self::render_pill(
                "book-win-pdf-mode-auto",
                "Auto",
                is_auto,
                editable,
                Box::new(|this, cx| this.set_pdf_mode(None, cx)),
                cx,
            ),
            Self::render_pill(
                "book-win-pdf-mode-comic",
                PdfMode::Comic.label(),
                is_comic_mode,
                editable,
                Box::new(|this, cx| this.set_pdf_mode(Some(PdfMode::Comic), cx)),
                cx,
            ),
            Self::render_pill(
                "book-win-pdf-mode-replica",
                PdfMode::PrintReplica.label(),
                is_print_replica,
                editable,
                Box::new(|this, cx| this.set_pdf_mode(Some(PdfMode::PrintReplica), cx)),
                cx,
            ),
            Self::render_pill(
                "book-win-pdf-mode-reflow",
                PdfMode::Reflow.label(),
                is_reflow,
                editable,
                Box::new(|this, cx| this.set_pdf_mode(Some(PdfMode::Reflow), cx)),
                cx,
            ),
        ];

        SectionCard::new(
            "PDF conversion",
            div()
                .rounded_lg()
                .border_1()
                .border_color(colors.border)
                .bg(colors.background)
                .p_4()
                .flex()
                .flex_col()
                .gap_2p5()
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::MEDIUM)
                                .child("PDF mode"),
                        )
                        .child(MutedText::new(subtitle)),
                )
                .child(SegmentedGroup::new(pdf_pills).wrap()),
        )
        .into_any_element()
    }

    fn render_reading_preset_section(&self, editable: bool, cx: &Context<Self>) -> AnyElement {
        let colors = cx.theme().colors;
        let snap = &self.snapshot;
        let book = &snap.book;
        let engine_ready = snap.engine_ready;
        let book_id = book.id.clone();
        let assigned_preset = book
            .typography_preset_id
            .as_deref()
            .and_then(|pid| snap.settings.preset_by_id(pid));

        let preset_label = assigned_preset
            .map(|p| p.name.clone())
            .unwrap_or_else(|| "None (Publisher defaults)".to_owned());
        let preset_summary = assigned_preset
            .map(SavedTypographyPreset::summary)
            .unwrap_or_else(|| "Preserves the book's original stylesheet unchanged.".to_owned());
        let edit_preset_id = assigned_preset.map(|p| p.id.clone());
        let book_id_for_new = book_id.clone();
        let book_id_for_preview = book_id;

        SectionCard::new(
            "Reading preset",
            div()
                .rounded_lg()
                .border_1()
                .border_color(colors.border)
                .bg(colors.background)
                .p_4()
                .flex()
                .flex_col()
                .gap_2p5()
                .when(editable, |col| {
                    let id_preview = book_id_for_preview.clone();
                    col.child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .id("book-win-preset-select")
                                    .flex_1()
                                    .min_w_0()
                                    .h_8()
                                    .px_3()
                                    .rounded(cx.theme().radius)
                                    .border_1()
                                    .border_color(colors.border)
                                    .bg(colors.background)
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(colors.secondary_hover))
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap_2()
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, ev: &MouseDownEvent, window, cx| {
                                            this.show_preset_menu(ev.position, window, cx);
                                        }),
                                    )
                                    .child(div().text_sm().truncate().child(preset_label.clone()))
                                    .child(
                                        Icon::new(I::ChevronDown)
                                            .size_4()
                                            .text_color(colors.muted_foreground),
                                    ),
                            )
                            .when_some(edit_preset_id, |row, pid| {
                                row.child(
                                    Button::new("book-win-edit-preset")
                                        .outline()
                                        .icon(I::Pencil)
                                        .label("Edit")
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            let pid = pid.clone();
                                            let _ = this.parent.update(cx, |app, cx| {
                                                app.open_preset_editor_window(
                                                    Some(pid),
                                                    None,
                                                    cx,
                                                );
                                            });
                                        })),
                                )
                            })
                            .when(assigned_preset.is_none(), |row| {
                                row.child(
                                    Button::new("book-win-create-preset")
                                        .outline()
                                        .icon(I::Plus)
                                        .label("New preset")
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            let bid = book_id_for_new.clone();
                                            let _ = this.parent.update(cx, |app, cx| {
                                                app.open_preset_editor_window(None, Some(bid), cx);
                                            });
                                        })),
                                )
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_3()
                            .child(div().flex_1().min_w_0().child(MutedText::new(preset_summary)))
                            .child(
                                div().flex_shrink_0().child(
                                    Button::new("book-win-live-preview")
                                        .outline()
                                        .small()
                                        .icon(I::Eye)
                                        .label("Preview")
                                        .tooltip("Preview this book page-by-page with your conversion settings applied")
                                        .disabled(!engine_ready)
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            let id = id_preview.clone();
                                            let _ = this.parent.update(cx, |app, cx| {
                                                app.open_book_preview_window_for(&id, cx);
                                            });
                                        })),
                                ),
                            ),
                    )
                })
                .when(!editable, |col| {
                    let id_preview_ro = book_id_for_preview;
                    col.child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_3()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .gap_1()
                                    .child(div().text_sm().child(preset_label))
                                    .when(book.status == Status::Complete, |c| {
                                        c.child(MutedText::new(
                                            "Queue again to change metadata or assign a different preset.",
                                        ))
                                    }),
                            )
                            .child(
                                Button::new("book-win-live-preview-ro")
                                    .outline()
                                    .small()
                                    .icon(I::Eye)
                                    .label("Preview")
                                    .tooltip("Preview this book page-by-page with your conversion settings applied")
                                    .disabled(!engine_ready)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        let id = id_preview_ro.clone();
                                        let _ = this.parent.update(cx, |app, cx| {
                                            app.open_book_preview_window_for(&id, cx);
                                        });
                                    })),
                            ),
                    )
                }),
        )
        .into_any_element()
    }

    fn render_toc_section(&self, cx: &Context<Self>) -> AnyElement {
        let colors = cx.theme().colors;
        let snap = &self.snapshot;
        let book_id = snap.book.id.clone();
        let toc_loaded = snap.toc_loaded;
        let toc_loading = snap.toc_loading;
        let total_entries = snap.toc.len();

        let header_caption = if toc_loading {
            "Loading table of contents…".to_owned()
        } else if toc_loaded {
            match total_entries {
                0 => "No chapters found".to_owned(),
                1 => "1 chapter".to_owned(),
                n => format!("{n} chapters"),
            }
        } else {
            "Inspect EPUB chapters and nesting".to_owned()
        };

        SectionCard::new(
            "Table of Contents",
            div()
                .rounded_lg()
                .border_1()
                .border_color(colors.border)
                .bg(colors.background)
                .flex()
                .flex_col()
                .child(
                    div()
                        .px_4()
                        .py_3()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .child(
                            div()
                                .id("book-win-toc-header")
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .items_center()
                                .gap_2()
                                .when(toc_loaded, |el| {
                                    el.cursor_pointer().on_click(cx.listener(|this, _, _, cx| {
                                        this.toc_open = !this.toc_open;
                                        cx.notify();
                                    }))
                                })
                                .child(
                                    Icon::new(if toc_loaded {
                                        if self.toc_open {
                                            I::ChevronDown
                                        } else {
                                            I::ChevronRight
                                        }
                                    } else {
                                        I::List
                                    })
                                    .size_4()
                                    .text_color(colors.muted_foreground),
                                )
                                .child(
                                    div()
                                        .text_sm()
                                        .font_weight(FontWeight::MEDIUM)
                                        .truncate()
                                        .child(header_caption),
                                ),
                        )
                        .when(!toc_loaded, |row| {
                            let id_toc = book_id.clone();
                            row.child(
                                Button::new("book-win-load-toc")
                                    .outline()
                                    .small()
                                    .icon(I::List)
                                    .label(if toc_loading { "Loading…" } else { "Load TOC" })
                                    .disabled(toc_loading || !snap.engine_ready)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.toc_open = true;
                                        this.snapshot.toc_loading = true;
                                        let id = id_toc.clone();
                                        let _ = this.parent.update(cx, |app, cx| {
                                            app.inspect_book_toc(&id, cx);
                                        });
                                        cx.notify();
                                    })),
                            )
                        })
                        .when(toc_loaded, |row| {
                            row.child(
                                Button::new("book-win-toggle-toc")
                                    .ghost()
                                    .small()
                                    .compact()
                                    .icon(if self.toc_open {
                                        I::ChevronDown
                                    } else {
                                        I::ChevronRight
                                    })
                                    .label(if self.toc_open { "Hide" } else { "Show" })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.toc_open = !this.toc_open;
                                        cx.notify();
                                    })),
                            )
                        }),
                )
                .when(self.toc_open && toc_loaded, |card| {
                    card.child(
                        div()
                            .border_t_1()
                            .border_color(colors.border)
                            .px_4()
                            .py_3()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .when(snap.toc.is_empty(), |list| {
                                list.child(MutedText::new("No Table of Contents entries found."))
                            })
                            .when(!snap.toc.is_empty(), |list| {
                                list.children(snap.toc.iter().take(MAX_TOC_ENTRIES).map(|entry| {
                                    let indent = px((entry.depth.min(4) as f32) * 14.0);
                                    let label = if entry.title.trim().is_empty() {
                                        entry.href.clone()
                                    } else {
                                        entry.title.clone()
                                    };
                                    div()
                                        .w_full()
                                        .min_w_0()
                                        .pl(indent)
                                        .py_0p5()
                                        .child(
                                            div()
                                                .text_xs()
                                                .truncate()
                                                .text_color(if entry.depth == 0 {
                                                    colors.foreground
                                                } else {
                                                    colors.muted_foreground
                                                })
                                                .when(entry.depth == 0, |el| {
                                                    el.font_weight(FontWeight::MEDIUM)
                                                })
                                                .child(label),
                                        )
                                }))
                                .when(total_entries > MAX_TOC_ENTRIES, |list| {
                                    list.child(
                                        div()
                                            .pt_1()
                                            .text_xs()
                                            .text_color(colors.muted_foreground)
                                            .child(format!(
                                                "Showing first {MAX_TOC_ENTRIES} of {total_entries} entries"
                                            )),
                                    )
                                })
                            }),
                    )
                }),
        )
        .into_any_element()
    }

    fn render_comic_section(&self, editable: bool, cx: &Context<Self>) -> AnyElement {
        let colors = cx.theme().colors;
        let snap = &self.snapshot;
        let book = &snap.book;
        let engine_ready = snap.engine_ready;
        let any_active = snap.any_active;
        let default_panel_mode = snap.settings.panel_mode;
        let effective_panel = book.panel_mode.unwrap_or(default_panel_mode);
        let book_id = book.id.clone();

        let id_rtl = book_id.clone();
        let id_ltr = book_id.clone();
        let id_pv = book_id.clone();
        let id_pg = book_id.clone();
        let id_po = book_id.clone();
        let id_comp = book_id.clone();
        let id_prev = book_id.clone();

        let dir_pills = [
            Self::render_pill(
                "book-win-rtl",
                "Right to left",
                book.direction == "rtl",
                editable,
                Box::new(move |this, cx| {
                    this.snapshot.book.direction = "rtl".into();
                    let id = id_rtl.clone();
                    let _ = this.parent.update(cx, |app, cx| {
                        app.set_book_direction(&id, "rtl", cx);
                    });
                    cx.notify();
                }),
                cx,
            ),
            Self::render_pill(
                "book-win-ltr",
                "Left to right",
                book.direction == "ltr",
                editable,
                Box::new(move |this, cx| {
                    this.snapshot.book.direction = "ltr".into();
                    let id = id_ltr.clone();
                    let _ = this.parent.update(cx, |app, cx| {
                        app.set_book_direction(&id, "ltr", cx);
                    });
                    cx.notify();
                }),
                cx,
            ),
        ];

        let panel_pills = [
            Self::render_pill(
                "book-win-panel-virtual",
                "Virtual",
                effective_panel == ComicPanelMode::VirtualPanels,
                editable,
                Box::new(move |this, cx| {
                    this.snapshot.book.panel_mode = Some(ComicPanelMode::VirtualPanels);
                    let id = id_pv.clone();
                    let _ = this.parent.update(cx, |app, cx| {
                        app.set_book_panel_mode_for(&id, ComicPanelMode::VirtualPanels, cx);
                    });
                    cx.notify();
                }),
                cx,
            ),
            Self::render_pill(
                "book-win-panel-guided",
                "Guided",
                effective_panel == ComicPanelMode::GuidedView,
                editable,
                Box::new(move |this, cx| {
                    this.snapshot.book.panel_mode = Some(ComicPanelMode::GuidedView);
                    let id = id_pg.clone();
                    let _ = this.parent.update(cx, |app, cx| {
                        app.set_book_panel_mode_for(&id, ComicPanelMode::GuidedView, cx);
                    });
                    cx.notify();
                }),
                cx,
            ),
            Self::render_pill(
                "book-win-panel-off",
                "Off",
                effective_panel == ComicPanelMode::Off,
                editable,
                Box::new(move |this, cx| {
                    this.snapshot.book.panel_mode = Some(ComicPanelMode::Off);
                    let id = id_po.clone();
                    let _ = this.parent.update(cx, |app, cx| {
                        app.set_book_panel_mode_for(&id, ComicPanelMode::Off, cx);
                    });
                    cx.notify();
                }),
                cx,
            ),
        ];

        let trim_lead = book.trim_leading_pages;
        let trim_trail = book.trim_trailing_pages;
        let can_add_trim =
            book.pages == 0 || trim_lead.saturating_add(trim_trail) < book.pages.saturating_sub(1);
        let trim_subtitle = if book.pages > 0 {
            let kept = book
                .pages
                .saturating_sub(trim_lead.saturating_add(trim_trail))
                .max(1);
            if book.pages == 1 {
                "Keeping 1 of 1 page".to_owned()
            } else {
                format!("Keeping {kept} of {} pages", book.pages)
            }
        } else {
            "Skip leading or trailing credit pages".to_owned()
        };

        let trimmer_controls = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_3()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .child(
                        div()
                            .text_xs()
                            .text_color(colors.muted_foreground)
                            .child("Skip first"),
                    )
                    .child(
                        Button::new("book-win-trim-lead-dec")
                            .outline()
                            .small()
                            .compact()
                            .icon(I::Minus)
                            .tooltip("Decrease skipped leading pages")
                            .disabled(!editable || trim_lead == 0)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.set_comic_trim(trim_lead.saturating_sub(1), trim_trail, cx);
                            })),
                    )
                    .child(
                        div()
                            .min_w(px(24.))
                            .text_center()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .child(trim_lead.to_string()),
                    )
                    .child(
                        Button::new("book-win-trim-lead-inc")
                            .outline()
                            .small()
                            .compact()
                            .icon(I::Plus)
                            .tooltip("Increase skipped leading pages")
                            .disabled(!editable || !can_add_trim)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.set_comic_trim(trim_lead.saturating_add(1), trim_trail, cx);
                            })),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .child(
                        div()
                            .text_xs()
                            .text_color(colors.muted_foreground)
                            .child("Skip last"),
                    )
                    .child(
                        Button::new("book-win-trim-trail-dec")
                            .outline()
                            .small()
                            .compact()
                            .icon(I::Minus)
                            .tooltip("Decrease skipped trailing pages")
                            .disabled(!editable || trim_trail == 0)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.set_comic_trim(trim_lead, trim_trail.saturating_sub(1), cx);
                            })),
                    )
                    .child(
                        div()
                            .min_w(px(24.))
                            .text_center()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .child(trim_trail.to_string()),
                    )
                    .child(
                        Button::new("book-win-trim-trail-inc")
                            .outline()
                            .small()
                            .compact()
                            .icon(I::Plus)
                            .tooltip("Increase skipped trailing pages")
                            .disabled(!editable || !can_add_trim)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.set_comic_trim(trim_lead, trim_trail.saturating_add(1), cx);
                            })),
                    ),
            );

        let preview_row = SettingRow::new(
            "Page & panel preview",
            "Inspect cropped pages and Guided View panels",
            Button::new("book-win-preview")
                .outline()
                .small()
                .icon(I::Eye)
                .label("Preview")
                .disabled(!engine_ready)
                .on_click(cx.listener(move |this, _, _, cx| {
                    let id = id_prev.clone();
                    let _ = this.parent.update(cx, |app, cx| {
                        app.open_comic_preview_window_for(&id, cx);
                    });
                })),
        );
        let preview_row = if editable {
            preview_row
        } else {
            preview_row.last()
        };

        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(SectionCard::new(
                "Comic options",
                div()
                    .rounded_lg()
                    .border_1()
                    .border_color(colors.border)
                    .bg(colors.background)
                    .flex()
                    .flex_col()
                    .child(SettingRow::new(
                        "Reading direction",
                        "Page turn order on Kindle",
                        SegmentedGroup::new(dir_pills),
                    ))
                    .child(SettingRow::new(
                        "Panel view",
                        "How panels advance when tapping",
                        SegmentedGroup::new(panel_pills),
                    ))
                    .child(SettingRow::new(
                        "Smart compression",
                        "Optimize images for smaller files while keeping art sharp",
                        Switch::new("book-win-compression")
                            .checked(book.compress)
                            .disabled(!editable)
                            .color(colors.primary)
                            .accessibility_label("Smart compression")
                            .on_change(cx.listener(move |this, _, _, cx| {
                                this.snapshot.book.compress = !this.snapshot.book.compress;
                                let id = id_comp.clone();
                                let _ = this.parent.update(cx, |app, cx| {
                                    app.toggle_book_compression(&id, cx);
                                });
                                cx.notify();
                            })),
                    ))
                    .child(
                        div()
                            .p_4()
                            .border_b_1()
                            .border_color(colors.border)
                            .flex()
                            .flex_col()
                            .gap_2p5()
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap_1()
                                    .child(
                                        div()
                                            .text_sm()
                                            .font_weight(FontWeight::MEDIUM)
                                            .child("Page trimmer"),
                                    )
                                    .child(MutedText::new(trim_subtitle)),
                            )
                            .child(trimmer_controls),
                    )
                    .child(preview_row)
                    .when(editable, |card| {
                        let split_buttons = SPLIT_MODES.into_iter().map(|(btn_id, label, mode)| {
                            let id_split = book_id.clone();
                            Button::new(btn_id)
                                .outline()
                                .small()
                                .compact()
                                .label(label)
                                .disabled(!engine_ready || any_active)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.flush_on_close(window, cx);
                                    let id = id_split.clone();
                                    let _ = this.parent.update(cx, |app, cx| {
                                        app.split_comic_volume(&id, mode, cx);
                                    });
                                }))
                        });
                        card.child(
                            div()
                                .p_4()
                                .flex()
                                .flex_col()
                                .gap_2p5()
                                .child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .gap_1()
                                        .child(
                                            div()
                                                .flex()
                                                .items_center()
                                                .gap_1p5()
                                                .child(
                                                    Icon::new(I::Scissors)
                                                        .size_3p5()
                                                        .text_color(colors.muted_foreground),
                                                )
                                                .child(
                                                    div()
                                                        .text_sm()
                                                        .font_weight(FontWeight::MEDIUM)
                                                        .child("Split volume"),
                                                ),
                                        )
                                        .child(MutedText::new(
                                            "Split large comic archives into separate CBZ parts without re-encoding",
                                        )),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .flex_wrap()
                                        .items_center()
                                        .gap_1p5()
                                        .children(split_buttons),
                                ),
                        )
                    }),
            ))
            .child(
                div()
                    .px_1()
                    .text_xs()
                    .text_color(colors.muted_foreground)
                    .child("Reading presets apply to reflowable text books (EPUB, MOBI, PDF, etc.)."),
            )
            .into_any_element()
    }

    fn render_overrides_section(&self, editable: bool, cx: &Context<Self>) -> AnyElement {
        let colors = cx.theme().colors;
        let snap = &self.snapshot;
        let book = &snap.book;
        let overrides = &book.overrides;
        let comic = book.kind == "comic";
        let override_count = overrides.count();
        let has_more_override_rows = true;

        let badge_text = if override_count == 0 {
            "Using global defaults".to_owned()
        } else {
            format!("{override_count} active")
        };

        let effective_model = overrides
            .kindle_model
            .unwrap_or(snap.settings.kindle_model)
            .resolve(snap.detected_model);
        let (model_w, model_h) = effective_model.dimensions();
        let model_subtitle = if overrides.kindle_model.is_some() {
            format!(
                "Overridden to {} ({model_w}×{model_h})",
                effective_model.label()
            )
        } else if snap.settings.kindle_model == KindleModel::Auto
            && snap.detected_model.is_some_and(|m| m != KindleModel::Auto)
        {
            format!(
                "Global Auto → {} ({model_w}×{model_h}, detected)",
                effective_model.label()
            )
        } else {
            format!(
                "Inherits global: {} ({model_w}×{model_h})",
                effective_model.label()
            )
        };

        SectionCard::new(
            "Per-book overrides",
            div()
                .rounded_lg()
                .border_1()
                .border_color(colors.border)
                .bg(colors.background)
                .flex()
                .flex_col()
                .child(
                    div()
                        .px_4()
                        .py_3()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(
                            div()
                                .id("book-win-overrides-header")
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .items_center()
                                .gap_2()
                                .cursor_pointer()
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.overrides_open = !this.overrides_open;
                                    cx.notify();
                                }))
                                .child(
                                    div()
                                        .text_sm()
                                        .font_weight(FontWeight::MEDIUM)
                                        .child("Conversion overrides"),
                                )
                                .child(if override_count > 0 {
                                    div()
                                        .px_2()
                                        .py_0p5()
                                        .rounded_full()
                                        .bg(colors.secondary)
                                        .text_xs()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(colors.foreground)
                                        .child(badge_text)
                                } else {
                                    div()
                                        .text_xs()
                                        .text_color(colors.muted_foreground)
                                        .child(badge_text)
                                }),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .flex_shrink_0()
                                .gap_1()
                                .when(!overrides.is_empty() && editable, |row| {
                                    row.child(
                                        Button::new("book-win-overrides-reset")
                                            .ghost()
                                            .small()
                                            .compact()
                                            .icon(I::RotateCcw)
                                            .label("Reset")
                                            .tooltip(
                                                "Reset all per-book overrides to global defaults",
                                            )
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.sync_override_model_select(None, window, cx);
                                                this.update_overrides(cx, BookOverrides::clear);
                                            })),
                                    )
                                })
                                .child(
                                    Button::new("book-win-overrides-toggle")
                                        .ghost()
                                        .small()
                                        .compact()
                                        .icon(if self.overrides_open {
                                            I::ChevronDown
                                        } else {
                                            I::ChevronRight
                                        })
                                        .tooltip(if self.overrides_open {
                                            "Collapse conversion overrides"
                                        } else {
                                            "Expand conversion overrides"
                                        })
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.overrides_open = !this.overrides_open;
                                            cx.notify();
                                        })),
                                ),
                        ),
                )
                .when(self.overrides_open, |card| {
                    let model_row = SettingRow::new(
                        "Target Kindle model",
                        model_subtitle,
                        div().w(px(220.)).child(
                            Select::new(&self.override_model_select)
                                .menu_width(px(290.))
                                .disabled(!editable)
                                .accessibility_label("Target Kindle model"),
                        ),
                    );
                    let model_row = if has_more_override_rows {
                        model_row
                    } else {
                        model_row.last()
                    };
                    card.child(
                        div()
                            .border_t_1()
                            .border_color(colors.border)
                            .flex()
                            .flex_col()
                            .child(model_row)
                            .when(comic, |col| {
                                let spread_pills = [
                                    Self::render_pill(
                                        "book-win-ovr-spread-global",
                                        "Global",
                                        overrides.spread_mode.is_none(),
                                        editable,
                                        Box::new(|this, cx| {
                                            this.update_overrides(cx, |o| o.spread_mode = None)
                                        }),
                                        cx,
                                    ),
                                    Self::render_pill(
                                        "book-win-ovr-spread-keep",
                                        "Keep",
                                        overrides.spread_mode == Some(SpreadMode::Keep),
                                        editable,
                                        Box::new(|this, cx| {
                                            this.update_overrides(cx, |o| {
                                                o.spread_mode = Some(SpreadMode::Keep)
                                            })
                                        }),
                                        cx,
                                    ),
                                    Self::render_pill(
                                        "book-win-ovr-spread-split",
                                        "Split",
                                        overrides.spread_mode == Some(SpreadMode::Split),
                                        editable,
                                        Box::new(|this, cx| {
                                            this.update_overrides(cx, |o| {
                                                o.spread_mode = Some(SpreadMode::Split)
                                            })
                                        }),
                                        cx,
                                    ),
                                    Self::render_pill(
                                        "book-win-ovr-spread-rotate",
                                        "Rotate",
                                        overrides.spread_mode == Some(SpreadMode::Rotate),
                                        editable,
                                        Box::new(|this, cx| {
                                            this.update_overrides(cx, |o| {
                                                o.spread_mode = Some(SpreadMode::Rotate)
                                            })
                                        }),
                                        cx,
                                    ),
                                ];

                                let mut sharpen_pills =
                                    Vec::with_capacity(ComicSharpen::all().len() + 1);
                                sharpen_pills.push(Self::render_pill(
                                    "book-win-ovr-sharp-global",
                                    "Global",
                                    overrides.comic_sharpen.is_none(),
                                    editable,
                                    Box::new(|this, cx| {
                                        this.update_overrides(cx, |o| o.comic_sharpen = None)
                                    }),
                                    cx,
                                ));
                                for &level in ComicSharpen::all() {
                                    let pid = match level {
                                        ComicSharpen::Off => "book-win-ovr-sharp-off",
                                        ComicSharpen::Subtle => "book-win-ovr-sharp-subtle",
                                        ComicSharpen::Medium => "book-win-ovr-sharp-medium",
                                        ComicSharpen::Crisp => "book-win-ovr-sharp-crisp",
                                    };
                                    sharpen_pills.push(Self::render_pill(
                                        pid,
                                        level.label(),
                                        overrides.comic_sharpen == Some(level),
                                        editable,
                                        Box::new(move |this, cx| {
                                            this.update_overrides(cx, |o| {
                                                o.comic_sharpen = Some(level)
                                            })
                                        }),
                                        cx,
                                    ));
                                }

                                let global_gamma = snap
                                    .settings
                                    .comic_gamma_pct
                                    .clamp(MIN_COMIC_GAMMA_PCT, MAX_COMIC_GAMMA_PCT);
                                let gamma_control = match overrides.comic_gamma_pct {
                                    None => Button::new("book-win-ovr-gamma-enable")
                                        .outline()
                                        .small()
                                        .label(format!("Global ({global_gamma}%)"))
                                        .tooltip("Click to override gamma for this comic")
                                        .disabled(!editable)
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.update_overrides(cx, |o| {
                                                o.comic_gamma_pct = Some(global_gamma);
                                            });
                                        }))
                                        .into_any_element(),
                                    Some(raw_gamma) => {
                                        let gamma = raw_gamma
                                            .clamp(MIN_COMIC_GAMMA_PCT, MAX_COMIC_GAMMA_PCT);
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap_1p5()
                                            .child(
                                                Button::new("book-win-ovr-gamma-dec")
                                                    .outline()
                                                    .small()
                                                    .compact()
                                                    .icon(I::Minus)
                                                    .tooltip("Darken midtones & line art")
                                                    .disabled(
                                                        !editable || gamma <= MIN_COMIC_GAMMA_PCT,
                                                    )
                                                    .on_click(cx.listener(
                                                        move |this, _, _, cx| {
                                                            let next = gamma
                                                                .saturating_sub(GAMMA_STEP_PCT)
                                                                .max(MIN_COMIC_GAMMA_PCT);
                                                            this.update_overrides(cx, |o| {
                                                                o.comic_gamma_pct = Some(next);
                                                            });
                                                        },
                                                    )),
                                            )
                                            .child(
                                                div()
                                                    .min_w(px(40.))
                                                    .text_center()
                                                    .text_xs()
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .child(format!("{gamma}%")),
                                            )
                                            .child(
                                                Button::new("book-win-ovr-gamma-inc")
                                                    .outline()
                                                    .small()
                                                    .compact()
                                                    .icon(I::Plus)
                                                    .tooltip("Lighten midtones & shading")
                                                    .disabled(
                                                        !editable || gamma >= MAX_COMIC_GAMMA_PCT,
                                                    )
                                                    .on_click(cx.listener(
                                                        move |this, _, _, cx| {
                                                            let next = gamma
                                                                .saturating_add(GAMMA_STEP_PCT)
                                                                .min(MAX_COMIC_GAMMA_PCT);
                                                            this.update_overrides(cx, |o| {
                                                                o.comic_gamma_pct = Some(next);
                                                            });
                                                        },
                                                    )),
                                            )
                                            .child(
                                                Button::new("book-win-ovr-gamma-reset")
                                                    .ghost()
                                                    .small()
                                                    .compact()
                                                    .icon(I::RotateCcw)
                                                    .label("Reset")
                                                    .tooltip("Revert to global gamma setting")
                                                    .disabled(!editable)
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.update_overrides(cx, |o| {
                                                            o.comic_gamma_pct = None;
                                                        });
                                                    })),
                                            )
                                            .into_any_element()
                                    }
                                };

                                let bool_specs = [
                                    BoolOverrideSpec {
                                        ids: [
                                            "book-win-ovr-crop-def",
                                            "book-win-ovr-crop-on",
                                            "book-win-ovr-crop-off",
                                        ],
                                        title: "Margin cropping",
                                        description: None,
                                        global_val: snap.settings.crop_margins,
                                        current: overrides.crop_margins,
                                        last: false,
                                        setter: |o, v| o.crop_margins = v,
                                    },
                                    BoolOverrideSpec {
                                        ids: [
                                            "book-win-ovr-slice-def",
                                            "book-win-ovr-slice-on",
                                            "book-win-ovr-slice-off",
                                        ],
                                        title: "Webtoon strip slicing",
                                        description: None,
                                        global_val: snap.settings.slice_webtoons,
                                        current: overrides.slice_webtoons,
                                        last: false,
                                        setter: |o, v| o.slice_webtoons = v,
                                    },
                                    BoolOverrideSpec {
                                        ids: [
                                            "book-win-ovr-rainbow-def",
                                            "book-win-ovr-rainbow-on",
                                            "book-win-ovr-rainbow-off",
                                        ],
                                        title: "Colorsoft rainbow eraser",
                                        description: None,
                                        global_val: snap.settings.rainbow_eraser,
                                        current: overrides.rainbow_eraser,
                                        last: false,
                                        setter: |o, v| o.rainbow_eraser = v,
                                    },
                                    BoolOverrideSpec {
                                        ids: [
                                            "book-win-ovr-clean-scans-def",
                                            "book-win-ovr-clean-scans-on",
                                            "book-win-ovr-clean-scans-off",
                                        ],
                                        title: "Clean scans",
                                        description: Some("Pure white paper & true black ink"),
                                        global_val: snap.settings.clean_scans,
                                        current: overrides.clean_scans,
                                        last: false,
                                        setter: |o, v| o.clean_scans = v,
                                    },
                                    BoolOverrideSpec {
                                        ids: [
                                            "book-win-ovr-one-bit-bw-def",
                                            "book-win-ovr-one-bit-bw-on",
                                            "book-win-ovr-one-bit-bw-off",
                                        ],
                                        title: "1-bit B&W manga",
                                        description: Some(
                                            "Shrink B&W/grayscale pages ~60–70% as 1-bit PNG (keeps color pages & smooth art)",
                                        ),
                                        global_val: snap.settings.one_bit_bw,
                                        current: overrides.one_bit_bw,
                                        last: false,
                                        setter: |o, v| o.one_bit_bw = v,
                                    },
                                    BoolOverrideSpec {
                                        ids: [
                                            "book-win-ovr-auto-stitch-def",
                                            "book-win-ovr-auto-stitch-on",
                                            "book-win-ovr-auto-stitch-off",
                                        ],
                                        title: "Auto-stitch split spreads",
                                        description: Some(
                                            "Join consecutive single pages into seamless spreads when seam continuity matches",
                                        ),
                                        global_val: snap.settings.auto_stitch_spreads,
                                        current: overrides.auto_stitch_spreads,
                                        last: false,
                                        setter: |o, v| o.auto_stitch_spreads = v,
                                    },
                                    BoolOverrideSpec {
                                        ids: [
                                            "book-win-ovr-facing-def",
                                            "book-win-ovr-facing-on",
                                            "book-win-ovr-facing-off",
                                        ],
                                        title: "Facing spreads",
                                        description: None,
                                        global_val: snap.settings.facing_pages,
                                        current: overrides.facing_pages,
                                        last: false,
                                        setter: |o, v| o.facing_pages = v,
                                    },
                                    BoolOverrideSpec {
                                        ids: [
                                            "book-win-ovr-scroll-def",
                                            "book-win-ovr-scroll-on",
                                            "book-win-ovr-scroll-off",
                                        ],
                                        title: "Webtoon scroll",
                                        description: None,
                                        global_val: snap.settings.webtoon_scroll,
                                        current: overrides.webtoon_scroll,
                                        last: false,
                                        setter: |o, v| o.webtoon_scroll = v,
                                    },
                                    BoolOverrideSpec {
                                        ids: [
                                            "book-win-ovr-hdv-def",
                                            "book-win-ovr-hdv-on",
                                            "book-win-ovr-hdv-off",
                                        ],
                                        title: "HDV tiled images",
                                        description: None,
                                        global_val: snap.settings.hdv_tiles,
                                        current: overrides.hdv_tiles,
                                        last: false,
                                        setter: |o, v| o.hdv_tiles = v,
                                    },
                                    BoolOverrideSpec {
                                        ids: [
                                            "book-win-ovr-thumbs-def",
                                            "book-win-ovr-thumbs-on",
                                            "book-win-ovr-thumbs-off",
                                        ],
                                        title: "Page thumbnails",
                                        description: None,
                                        global_val: snap.settings.thumbnails,
                                        current: overrides.thumbnails,
                                        last: false,
                                        setter: |o, v| o.thumbnails = v,
                                    },
                                    BoolOverrideSpec {
                                        ids: [
                                            "book-win-ovr-contrast-def",
                                            "book-win-ovr-contrast-on",
                                            "book-win-ovr-contrast-off",
                                        ],
                                        title: "Auto-contrast",
                                        description: None,
                                        global_val: snap.settings.auto_contrast,
                                        current: overrides.auto_contrast,
                                        last: true,
                                        setter: |o, v| o.auto_contrast = v,
                                    },
                                ];

                                col.child(SettingRow::new(
                                    "Double-page spreads",
                                    format!(
                                        "Global default: {}",
                                        spread_mode_label(snap.settings.spread_mode)
                                    ),
                                    SegmentedGroup::new(spread_pills),
                                ))
                                .child(
                                    div()
                                        .p_4()
                                        .border_b_1()
                                        .border_color(colors.border)
                                        .flex()
                                        .flex_col()
                                        .gap_2p5()
                                        .child(
                                            div()
                                                .flex()
                                                .flex_col()
                                                .gap_1()
                                                .child(
                                                    div()
                                                        .text_sm()
                                                        .font_weight(FontWeight::MEDIUM)
                                                        .child("Sharpening"),
                                                )
                                                .child(MutedText::new(format!(
                                                    "Global default: {}",
                                                    snap.settings.comic_sharpen.label()
                                                ))),
                                        )
                                        .child(SegmentedGroup::new(sharpen_pills).wrap()),
                                )
                                .child(SettingRow::new(
                                    "Gamma / black level",
                                    format!("Global default: {global_gamma}%"),
                                    gamma_control,
                                ))
                                .children(
                                    bool_specs.into_iter().map(|spec| {
                                        Self::render_bool_override_row(spec, editable, cx)
                                    }),
                                )
                            })
                            .when(!comic, |col| {
                                let sidecar_specs = [
                                    BoolOverrideSpec {
                                        ids: [
                                            "book-win-ovr-xray-def",
                                            "book-win-ovr-xray-on",
                                            "book-win-ovr-xray-off",
                                        ],
                                        title: "Offline X-Ray (.asc)",
                                        description: Some(
                                            "Generate local character & term index sidecar for Kindle X-Ray",
                                        ),
                                        global_val: snap.settings.generate_xray,
                                        current: overrides.generate_xray,
                                        last: false,
                                        setter: |o, v| o.generate_xray = v,
                                    },
                                    BoolOverrideSpec {
                                        ids: [
                                            "book-win-ovr-wordwise-def",
                                            "book-win-ovr-wordwise-on",
                                            "book-win-ovr-wordwise-off",
                                        ],
                                        title: "Offline Word Wise (.kll)",
                                        description: Some(
                                            "Generate inline vocabulary definitions for difficult English words",
                                        ),
                                        global_val: snap.settings.generate_wordwise,
                                        current: overrides.generate_wordwise,
                                        last: false,
                                        setter: |o, v| o.generate_wordwise = v,
                                    },
                                ];
                                let global_ww_diff = snap
                                    .settings
                                    .wordwise_difficulty
                                    .clamp(MIN_WORDWISE_DIFFICULTY, MAX_WORDWISE_DIFFICULTY);
                                let mut ww_pills = Vec::with_capacity(6);
                                ww_pills.push(Self::render_pill(
                                    "book-win-ovr-ww-diff-global",
                                    "Global",
                                    overrides.wordwise_difficulty.is_none(),
                                    editable,
                                    Box::new(|this, cx| {
                                        this.update_overrides(cx, |o| o.wordwise_difficulty = None)
                                    }),
                                    cx,
                                ));
                                for level in MIN_WORDWISE_DIFFICULTY..=MAX_WORDWISE_DIFFICULTY {
                                    let pid = match level {
                                        1 => "book-win-ovr-ww-diff-1",
                                        2 => "book-win-ovr-ww-diff-2",
                                        3 => "book-win-ovr-ww-diff-3",
                                        4 => "book-win-ovr-ww-diff-4",
                                        _ => "book-win-ovr-ww-diff-5",
                                    };
                                    let lbl = match level {
                                        1 => "1",
                                        2 => "2",
                                        3 => "3",
                                        4 => "4",
                                        _ => "5",
                                    };
                                    ww_pills.push(Self::render_pill(
                                        pid,
                                        lbl,
                                        overrides.wordwise_difficulty == Some(level),
                                        editable,
                                        Box::new(move |this, cx| {
                                            this.update_overrides(cx, |o| {
                                                o.wordwise_difficulty = Some(level)
                                            })
                                        }),
                                        cx,
                                    ));
                                }
                                col.children(
                                    sidecar_specs.into_iter().map(|spec| {
                                        Self::render_bool_override_row(spec, editable, cx)
                                    }),
                                )
                                .child(
                                    SettingRow::new(
                                        "Word Wise hint density",
                                        format!(
                                            "1 = fewest hints, 5 = most hints (Global: {global_ww_diff})"
                                        ),
                                        SegmentedGroup::new(ww_pills),
                                    )
                                    .last(),
                                )
                            }),
                    )
                }),
        )
        .into_any_element()
    }
}

impl Render for BookDetailsWindow {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.theme().colors;
        let snap = &self.snapshot;
        let book = &snap.book;
        let is_active = snap.is_active;
        let any_active = snap.any_active;
        let engine_ready = snap.engine_ready;

        let editable = book.editable() && !is_active;
        let book_id = book.id.clone();
        let comic = book.kind == "comic";
        let is_pdf = snapshot_has_extension(snap, "pdf");
        let show_toc = !comic
            && (snapshot_has_extension(snap, "epub") || snap.toc_loaded || !snap.toc.is_empty());

        let id_export = book_id.clone();
        let id_reveal_out = book_id.clone();
        let id_retry = book_id.clone();
        let id_requeue = book_id.clone();
        let id_source = book_id.clone();
        let id_remove = book_id;

        let status_summary = if book.output_bytes > 0 {
            format!(
                "{} · {}",
                book.status.label(),
                human_bytes(book.output_bytes)
            )
        } else {
            book.status.label().to_owned()
        };

        let metadata_section = self.render_metadata_section(editable, cx);
        let pdf_mode_section = if is_pdf {
            Some(self.render_pdf_mode_section(editable, cx))
        } else {
            None
        };
        let reading_preset_section = if !comic {
            Some(self.render_reading_preset_section(editable, cx))
        } else {
            None
        };
        let toc_section = if show_toc {
            Some(self.render_toc_section(cx))
        } else {
            None
        };
        let comic_section = if comic {
            Some(self.render_comic_section(editable, cx))
        } else {
            None
        };
        let overrides_section = self.render_overrides_section(editable, cx);

        div()
            .id("book-details-window")
            .key_context("BookDetails")
            .track_focus(&self.focus)
            .size_full()
            .flex()
            .flex_col()
            .bg(colors.background)
            .text_color(colors.foreground)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if event.keystroke.modifiers.modified() {
                    return;
                }
                match event.keystroke.key.as_str() {
                    "escape" => {
                        this.flush_on_close(window, cx);
                        this.clear_resources(cx);
                        this.notify_parent_closed(cx);
                        window.remove_window();
                    }
                    "pageup" if this.focus.is_focused(window) => {
                        super::window_vlist::scroll_handle_page(&this.scroll_handle, false);
                        cx.notify();
                    }
                    "pagedown" if this.focus.is_focused(window) => {
                        super::window_vlist::scroll_handle_page(&this.scroll_handle, true);
                        cx.notify();
                    }
                    "home" if this.focus.is_focused(window) => {
                        super::window_vlist::scroll_handle_to_top(&this.scroll_handle);
                        cx.notify();
                    }
                    "end" if this.focus.is_focused(window) => {
                        super::window_vlist::scroll_handle_to_bottom(&this.scroll_handle);
                        cx.notify();
                    }
                    "up" if this.focus.is_focused(window) => {
                        super::window_vlist::scroll_handle_by(&this.scroll_handle, px(72.));
                        cx.notify();
                    }
                    "down" if this.focus.is_focused(window) => {
                        super::window_vlist::scroll_handle_by(&this.scroll_handle, px(-72.));
                        cx.notify();
                    }
                    _ => {}
                }
            }))
            .on_action(cx.listener(|this, _: &crate::Quit, _, cx| {
                let _ = this.parent.update(cx, |app, cx| {
                    if app.can_close(cx) {
                        cx.quit();
                    }
                });
            }))
            .on_action(cx.listener(|this, _: &crate::PasteFiles, _, cx| {
                if this.snapshot.book.editable() && !this.snapshot.is_active {
                    let id = this.book_id.clone();
                    let _ = this
                        .parent
                        .update(cx, |app, cx| app.paste_cover_for_book(&id, cx));
                }
            }))
            .on_action(
                cx.listener(|this, action: &AssignBookPresetAction, _, cx| {
                    if this.book_id != action.book_id
                        || !this.snapshot.book.editable()
                        || this.snapshot.is_active
                    {
                        return;
                    }
                    let book_id = action.book_id.clone();
                    let preset_id = action.preset_id.clone();
                    this.snapshot.book.typography_preset_id = preset_id.clone();
                    let _ = this.parent.update(cx, |app, cx| {
                        app.assign_book_typography_preset(&book_id, preset_id, cx);
                    });
                    cx.notify();
                }),
            )
            .on_action(cx.listener(|this, action: &OpenNewPresetAction, _, cx| {
                let assign = action.assign_to_book_id.clone();
                let _ = this.parent.update(cx, |app, cx| {
                    app.open_preset_editor_window(None, assign, cx);
                });
            }))
            .child(
                self.title_bar_view
                    .clone()
                    .cached(CachedWindowTitleBar::cache_style()),
            )
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .child(
                        div()
                            .id("book-details-scroll")
                            .size_full()
                            .overflow_y_scroll()
                            .track_scroll(&self.scroll_handle)
                            .px_6()
                            .py_5()
                            .child(
                        div()
                            .w_full()
                            .flex()
                            .flex_col()
                            .gap_5()
                            .when(
                                book.status.active() && book.status != Status::Inspecting,
                                |body| {
                                    let pct = (book.progress.clamp(0.0, 1.0) * 100.0).round() as u32;
                                    body.child(
                                        div()
                                            .rounded_lg()
                                            .border_1()
                                            .border_color(colors.border)
                                            .bg(colors.secondary)
                                            .p_3p5()
                                            .flex()
                                            .flex_col()
                                            .gap_2()
                                            .child(
                                                div()
                                                    .flex()
                                                    .items_center()
                                                    .justify_between()
                                                    .gap_2()
                                                    .child(
                                                        div()
                                                            .flex_1()
                                                            .min_w_0()
                                                            .truncate()
                                                            .text_xs()
                                                            .font_weight(FontWeight::MEDIUM)
                                                            .text_color(colors.muted_foreground)
                                                            .child(if book.message.is_empty() {
                                                                book.status.label().to_owned()
                                                            } else {
                                                                book.message.clone()
                                                            }),
                                                    )
                                                    .child(
                                                        div()
                                                            .flex()
                                                            .items_center()
                                                            .flex_shrink_0()
                                                            .gap_2()
                                                            .child(
                                                                div()
                                                                    .text_xs()
                                                                    .font_weight(FontWeight::MEDIUM)
                                                                    .text_color(colors.foreground)
                                                                    .child(format!("{pct}%")),
                                                            )
                                                            .when(is_active, |row| {
                                                                row.child(
                                                                    Button::new(
                                                                        "book-win-cancel-active",
                                                                    )
                                                                    .outline()
                                                                    .small()
                                                                    .compact()
                                                                    .icon(I::X)
                                                                    .label("Cancel")
                                                                    .tooltip(
                                                                        "Cancel active conversion",
                                                                    )
                                                                    .on_click(cx.listener(
                                                                        |this, _, _, cx| {
                                                                            let _ = this
                                                                                .parent
                                                                                .update(
                                                                                    cx,
                                                                                    |app, cx| {
                                                                                        app.cancel_active_job(cx);
                                                                                    },
                                                                                );
                                                                        },
                                                                    )),
                                                                )
                                                            }),
                                                    ),
                                            )
                                            .child(ProgressMeter::new(book.progress, px(5.))),
                                    )
                                },
                            )
                            .when(book.status == Status::Failed && !book.message.is_empty(), |body| {
                                body.child(
                                    div()
                                        .rounded_lg()
                                        .border_1()
                                        .border_color(colors.border)
                                        .bg(colors.secondary)
                                        .p_3p5()
                                        .flex()
                                        .items_start()
                                        .justify_between()
                                        .gap_3()
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .flex()
                                                .items_start()
                                                .gap_2()
                                                .child(
                                                    Icon::new(I::CircleAlert)
                                                        .size_4()
                                                        .mt_0p5()
                                                        .text_color(colors.warning),
                                                )
                                                .child(
                                                    div()
                                                        .text_sm()
                                                        .text_color(colors.warning)
                                                        .child(truncate_message(
                                                            &book.message,
                                                            320,
                                                        )),
                                                ),
                                        )
                                        .child(
                                            Button::new("book-win-logs")
                                                .outline()
                                                .small()
                                                .label("Logs")
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    let _ = this.parent.update(cx, |app, _| {
                                                        app.reveal_logs();
                                                    });
                                                })),
                                        ),
                                )
                            })
                            .child(metadata_section)
                            .when_some(pdf_mode_section, |body, sec| body.child(sec))
                            .when_some(reading_preset_section, |body, sec| body.child(sec))
                            .when_some(toc_section, |body, sec| body.child(sec))
                            .when_some(comic_section, |body, sec| body.child(sec))
                            .child(overrides_section),
                        ),
                    )
                    .child(
                        div().absolute().inset_0().child(
                            Scrollbar::vertical(&self.scroll_handle)
                                .id("book-details-scrollbar")
                                .viewport_from_layout(),
                        ),
                    ),
            )
            .child(
                div()
                    .px_5()
                    .py_3()
                    .flex_shrink_0()
                    .border_t_1()
                    .border_color(colors.border)
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap_x_3()
                    .gap_y_2()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .flex_shrink_0()
                            .child(
                                Icon::new(match book.status {
                                    Status::Complete => I::CircleCheck,
                                    Status::Failed => I::CircleAlert,
                                    _ => I::Info,
                                })
                                .size_4()
                                .text_color(match book.status {
                                    Status::Complete => colors.success,
                                    Status::Failed => colors.warning,
                                    _ => colors.muted_foreground,
                                }),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(colors.muted_foreground)
                                    .child(status_summary),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .justify_end()
                            .min_w_0()
                            .gap_1p5()
                            .when(book.output.is_some(), |row| {
                                row.child(
                                    Button::new("book-win-export")
                                        .outline()
                                        .small()
                                        .icon(I::Download)
                                        .label("Export KFX…")
                                        .tooltip("Export converted KFX and sidecars to a folder")
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.flush_on_close(window, cx);
                                            let id = id_export.clone();
                                            let _ = this.parent.update(cx, |app, cx| {
                                                app.export_book_by_id(&id, window, cx);
                                            });
                                        })),
                                )
                                .child(
                                    Button::new("book-win-reveal-output")
                                        .outline()
                                        .small()
                                        .icon(I::FolderOpen)
                                        .label("Show output")
                                        .tooltip("Show converted book in Finder")
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            let id = id_reveal_out.clone();
                                            let _ = this.parent.update(cx, |app, _| {
                                                app.reveal_book_output(&id);
                                            });
                                        })),
                                )
                            })
                            .when(book.status == Status::Failed, |row| {
                                row.child(
                                    Button::new("book-win-retry")
                                        .primary()
                                        .small()
                                        .label("Retry")
                                        .disabled(any_active || !engine_ready)
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.flush_on_close(window, cx);
                                            let id = id_retry.clone();
                                            let _ = this.parent.update(cx, |app, cx| {
                                                app.retry_book(&id, cx);
                                            });
                                        })),
                                )
                            })
                            .when(book.status == Status::Complete, |row| {
                                row.child(
                                    Button::new("book-win-requeue")
                                        .outline()
                                        .small()
                                        .label("Queue again")
                                        .disabled(is_active)
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            let id = id_requeue.clone();
                                            let _ = this.parent.update(cx, |app, cx| {
                                                app.requeue_book(&id, window, cx);
                                            });
                                        })),
                                )
                            })
                            .child(
                                Button::new("book-win-source")
                                    .ghost()
                                    .small()
                                    .label("Show source")
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        let id = id_source.clone();
                                        let _ = this.parent.update(cx, |app, _| {
                                            app.reveal_book_source(&id);
                                        });
                                    })),
                            )
                            .when(!book.status.active() && !is_active, |row| {
                                row.child(
                                    Button::new("book-win-remove")
                                        .ghost()
                                        .small()
                                        .icon(I::Trash)
                                        .label("Remove")
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.metadata_dirty = false;
                                            this.clear_resources(cx);
                                            let id = id_remove.clone();
                                            let _ = this.parent.update(cx, |app, cx| {
                                                app.remove_book(&id, cx);
                                            });
                                            this.notify_parent_closed(cx);
                                            window.remove_window();
                                        })),
                                )
                            }),
                    ),
            )
            .into_any_element()
    }
}
