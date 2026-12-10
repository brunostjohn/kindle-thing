mod actions;
mod book_sections;
mod comic_section;
mod footer;
mod metadata_more;
mod metadata_section;
mod overrides_comic;
mod overrides_section;
mod sync;
mod view;

use super::{
    KindleThing,
    components::{
        BookLanguageItem, CachedBookCoverView, CachedWindowTitleBar, OverrideKindleModelItem,
        canonical_language_code,
    },
};
use crate::{
    appearance,
    engine::{splitter::SplitMode, typography::TocEntry},
    model::{Book, BookOverrides},
    settings::{KindleModel, Settings, SpreadMode},
};
use gpui_kit::{
    component::{
        IndexPath,
        input::{InputEvent, InputState, TextareaState},
        select::{SearchableVec, SelectEvent, SelectState},
    },
    *,
};
use std::rc::Rc;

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
        SpreadMode::Both => "Split + Full",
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
        let toc_open = !snapshot.toc_loaded || !snapshot.toc.is_empty();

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
}
