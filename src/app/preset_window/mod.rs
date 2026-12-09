mod actions;
mod editor_pane;
mod preview_pane;
mod render;

use super::{
    KindleThing,
    components::{CachedTypographyPreviewView, CachedWindowTitleBar, ReadingPresetItem},
};
use crate::{
    appearance,
    engine::typography::{
        LiveBookExcerpt, PreviewRenderOptions, PreviewTheme, PreviewViewport, ReadingPreset,
        TypographyConfig,
    },
    settings::SavedTypographyPreset,
};
use gpui_kit::{
    component::{
        IndexPath,
        input::{EditorState, InputEvent, InputState},
        select::{SearchableVec, SelectEvent, SelectState},
    },
    *,
};
use render::render_pill;
use std::rc::Rc;

pub struct PresetEditorWindow {
    parent: WeakEntity<KindleThing>,
    /// Existing preset ID if editing, or newly generated ID if creating.
    pub preset_id: String,
    is_new: bool,
    /// Optional book to auto-assign this preset to upon saving (when created from Book details).
    assign_to_book_id: Option<String>,
    config: TypographyConfig,
    viewport: PreviewViewport,
    preview_theme: PreviewTheme,
    font_scale_pct: u16,
    book_excerpt: Option<LiveBookExcerpt>,
    use_book_excerpt: bool,
    syncing_inputs: bool,
    dirty: bool,
    discarding: bool,
    saved_once: bool,
    css_preview_gen: u64,
    last_window_title: String,
    title_bar_view: Entity<CachedWindowTitleBar>,
    name_input: Entity<InputState>,
    template_select: Entity<SelectState<SearchableVec<ReadingPresetItem>>>,
    css_editor: Entity<EditorState>,
    preview_view: Entity<CachedTypographyPreviewView>,
    editor_scroll: ScrollHandle,
    preview_scroll: ScrollHandle,
    focus: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

fn format_preset_title(raw_name: &str, is_new: bool) -> String {
    let trimmed = raw_name.trim();
    if trimmed.is_empty() {
        if is_new {
            "New preset".to_owned()
        } else {
            "Edit preset".to_owned()
        }
    } else {
        format!("{trimmed} · Preset")
    }
}

impl PresetEditorWindow {
    pub fn new(
        parent: WeakEntity<KindleThing>,
        existing: Option<SavedTypographyPreset>,
        assign_to_book_id: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        appearance::apply_system(window, cx);
        let is_new = existing.is_none();
        let (preset_id, initial_name, config) = match existing {
            Some(p) => (p.id, p.name, p.typography),
            None => (
                uuid::Uuid::new_v4().to_string(),
                String::new(),
                TypographyConfig::default(),
            ),
        };
        let initial_title = format_preset_title(&initial_name, is_new);
        let weak_close_bar = cx.entity().downgrade();
        let title_bar_view = cx.new(|_| {
            CachedWindowTitleBar::new(
                initial_title.clone(),
                Some(Rc::new(move |window, cx| {
                    let _ = weak_close_bar.update(cx, |this, cx| {
                        this.auto_save_on_close(cx);
                        this.clear_resources(cx);
                        this.notify_parent_closed(cx);
                    });
                    window.remove_window();
                })),
            )
        });

        let name_input = cx.new(|cx| {
            let mut state = InputState::new(window, cx).placeholder("e.g. Classic Novel");
            if !initial_name.is_empty() {
                state.set_value(initial_name.clone(), window, cx);
            }
            state
        });
        let initial_template_ix = ReadingPreset::all()
            .iter()
            .position(|&p| p == config.preset)
            .map(|row| IndexPath::default().row(row));
        let template_select = cx.new(|cx| {
            SelectState::new(
                SearchableVec::new(ReadingPresetItem::all()),
                initial_template_ix,
                window,
                cx,
            )
        });
        let initial_css = config.custom_css.clone();
        let css_editor = cx.new(|cx| {
            let mut state = EditorState::new(window, cx)
                .language("css")
                .line_number(true)
                .soft_wrap(true);
            if !initial_css.is_empty() {
                state.set_value(initial_css, window, cx);
            }
            state
        });

        let preview_view = cx.new(|_| CachedTypographyPreviewView::new());

        let mut subscriptions = Vec::new();
        subscriptions.push(
            cx.subscribe_in(&name_input, window, |this, _, event, window, cx| {
                if this.syncing_inputs {
                    return;
                }
                if matches!(event, InputEvent::Change) {
                    this.dirty = true;
                    this.sync_window_title(window, cx);
                }
            }),
        );
        subscriptions.push(
            cx.subscribe_in(&template_select, window, |this, _, event, _, cx| {
                if this.syncing_inputs {
                    return;
                }
                if let SelectEvent::Confirm(Some(preset)) = event {
                    this.set_template(*preset, cx);
                }
            }),
        );
        subscriptions.push(
            cx.subscribe_in(&css_editor, window, |this, _, event, _, cx| {
                if this.syncing_inputs {
                    return;
                }
                let is_blur = matches!(event, InputEvent::Blur);
                if matches!(event, InputEvent::Change | InputEvent::Blur) {
                    let raw = this.css_editor.read(cx).value().to_string();
                    if this.config.custom_css != raw {
                        let was_noop = this.config.is_noop();
                        this.config.custom_css = raw;
                        this.dirty = true;
                        this.css_preview_gen = this.css_preview_gen.wrapping_add(1);
                        if is_blur {
                            this.refresh_preview(cx);
                        } else {
                            let gen_id = this.css_preview_gen;
                            cx.spawn(async move |weak, cx| {
                                cx.background_executor()
                                    .timer(std::time::Duration::from_millis(120))
                                    .await;
                                let _ = weak.update(cx, |win, cx| {
                                    if win.css_preview_gen == gen_id {
                                        win.refresh_preview(cx);
                                    }
                                });
                            })
                            .detach();
                        }
                        if was_noop != this.config.is_noop() {
                            cx.notify();
                        }
                    } else if is_blur {
                        this.refresh_preview(cx);
                    }
                }
            }),
        );

        let weak_theme = cx.entity().downgrade();
        subscriptions.push(window.observe_window_appearance(move |window, cx| {
            let _ = weak_theme.update(cx, |this, cx| {
                appearance::apply_system(window, cx);
                this.title_bar_view.update(cx, |_, cx| cx.notify());
                this.preview_view.update(cx, |_, cx| cx.notify());
                cx.notify();
            });
        }));

        let weak_close = cx.entity().downgrade();
        window.on_window_should_close(cx, move |_, cx| {
            let _ = weak_close.update(cx, |this, cx| {
                this.auto_save_on_close(cx);
                this.clear_resources(cx);
                this.notify_parent_closed(cx);
            });
            true
        });

        let focus = cx.focus_handle();
        if is_new {
            name_input.update(cx, |input, cx| input.focus(window, cx));
        } else {
            focus.focus(window, cx);
        }

        let mut win = Self {
            parent,
            preset_id,
            is_new,
            assign_to_book_id,
            config,
            viewport: PreviewViewport::Paperwhite,
            preview_theme: PreviewTheme::EInkLight,
            font_scale_pct: 100,
            book_excerpt: None,
            use_book_excerpt: false,
            syncing_inputs: false,
            dirty: false,
            discarding: false,
            saved_once: false,
            css_preview_gen: 0,
            last_window_title: initial_title,
            title_bar_view,
            name_input,
            template_select,
            css_editor,
            preview_view,
            editor_scroll: ScrollHandle::new(),
            preview_scroll: ScrollHandle::new(),
            focus,
            _subscriptions: subscriptions,
        };
        win.refresh_preview(cx);
        win
    }

    pub fn clear_resources(&mut self, _cx: &mut Context<Self>) {}

    pub(super) fn notify_parent_closed(&self, cx: &mut Context<Self>) {
        let _ = self.parent.update(cx, |app, _| {
            app.on_preset_window_closed();
        });
    }

    /// Synchronously extract any unsaved preset for `KindleThing::can_close` without re-entering
    /// the parent entity.
    pub fn take_pending_preset_on_close(
        &mut self,
        cx: &App,
    ) -> Option<(SavedTypographyPreset, Option<String>)> {
        if self.discarding || self.saved_once {
            return None;
        }
        self.config.custom_css = self.css_editor.read(cx).value().to_string();
        let has_name = !self.name_input.read(cx).value().trim().is_empty();
        if self.is_new && !has_name && self.config.is_noop() {
            return None;
        }
        if !self.dirty && !self.is_new {
            return None;
        }
        let preset = SavedTypographyPreset {
            id: self.preset_id.clone(),
            name: self.resolved_name(cx),
            typography: self.config.clone(),
        };
        let assign_book = self.assign_to_book_id.take();
        self.is_new = false;
        self.dirty = false;
        self.saved_once = true;
        Some((preset, assign_book))
    }

    pub fn load_preset(
        &mut self,
        existing: Option<SavedTypographyPreset>,
        assign_to_book_id: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // If re-opening the exact same preset that's already loaded, preserve any unsaved edits
        // and simply update `assign_to_book_id` if provided.
        if let Some(ref p) = existing
            && !self.is_new
            && self.preset_id == p.id
        {
            if assign_to_book_id.is_some() {
                self.assign_to_book_id = assign_to_book_id;
            }
            return;
        }

        // Auto-save any pending edits on the previous preset before switching!
        self.auto_save_on_close(cx);

        self.is_new = existing.is_none();
        self.assign_to_book_id = assign_to_book_id;
        self.dirty = false;
        self.discarding = false;
        self.saved_once = false;

        let (preset_id, name, config) = match existing {
            Some(p) => (p.id, p.name, p.typography),
            None => (
                uuid::Uuid::new_v4().to_string(),
                String::new(),
                TypographyConfig::default(),
            ),
        };
        self.preset_id = preset_id;
        self.config = config;
        super::window_vlist::scroll_handle_to_top(&self.editor_scroll);
        super::window_vlist::scroll_handle_to_top(&self.preview_scroll);
        let css = self.config.custom_css.clone();
        let preset_val = self.config.preset;
        self.syncing_inputs = true;
        self.name_input
            .update(cx, |input, cx| input.set_value(name, window, cx));
        self.template_select.update(cx, |sel, cx| {
            sel.set_selected_value(&preset_val, window, cx)
        });
        self.css_editor
            .update(cx, |editor, cx| editor.set_value(css, window, cx));
        self.syncing_inputs = false;
        self.refresh_preview(cx);
        self.sync_window_title(window, cx);
        if self.is_new {
            self.name_input
                .update(cx, |input, cx| input.focus(window, cx));
        }
        cx.notify();
    }

    pub fn set_book_excerpt(&mut self, excerpt: Option<LiveBookExcerpt>, cx: &mut Context<Self>) {
        self.book_excerpt = excerpt;
        self.use_book_excerpt = self.book_excerpt.is_some();
        self.refresh_preview(cx);
        cx.notify();
    }

    pub(super) fn sync_window_title(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let raw_name = self.name_input.read(cx).value();
        let next = format_preset_title(&raw_name, self.is_new);
        if self.last_window_title != next {
            self.last_window_title = next.clone();
            self.title_bar_view
                .update(cx, |bar, cx| bar.set_title(next.clone(), cx));
            window.set_window_title(&next);
        }
    }

    pub(super) fn refresh_preview(&mut self, cx: &mut Context<Self>) {
        let cfg = self.config.clone();
        let opts = PreviewRenderOptions {
            viewport: self.viewport,
            theme: self.preview_theme,
            font_scale_pct: self.font_scale_pct,
            custom_excerpt: if self.use_book_excerpt {
                self.book_excerpt.clone()
            } else {
                None
            },
        };
        self.preview_view
            .update(cx, |view, cx| view.set_preview(cfg, opts, cx));
    }

    pub(super) fn resolved_name(&self, cx: &App) -> String {
        let trimmed = self.name_input.read(cx).value().trim().to_owned();
        if trimmed.is_empty() {
            "Untitled preset".to_owned()
        } else {
            trimmed
        }
    }
}
