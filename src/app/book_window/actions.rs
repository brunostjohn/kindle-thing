use super::{BookDetailsWindow, BookMetadataEdit, PillAction, parse_tags, snapshot_has_extension};
use crate::{
    app::actions::{AssignBookPresetAction, OpenNewPresetAction},
    model::BookOverrides,
    settings::PdfMode,
};
use gpui_kit::{
    assets::IconName as I,
    component::{ActiveTheme as _, Icon, native_menu::NativeMenu},
    prelude::FluentBuilder,
    *,
};
use std::time::Duration;

impl BookDetailsWindow {
    pub(super) fn save_metadata(
        &mut self,
        persist_now: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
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

    pub(super) fn auto_fill_sorts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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

    pub(super) fn update_overrides(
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

    pub(super) fn set_pdf_mode(&mut self, mode: Option<PdfMode>, cx: &mut Context<Self>) {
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

    pub(super) fn set_comic_trim(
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

    pub(super) fn show_preset_menu(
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

    pub(super) fn render_pill(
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
}
