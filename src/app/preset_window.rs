use super::{
    KindleThing,
    components::{
        CachedTypographyPreviewView, CachedWindowTitleBar, MutedText, SegmentedGroup, SettingRow,
        rgb_to_render_image,
    },
};
use crate::{
    appearance,
    engine::typography::{
        LiveBookExcerpt, PreviewRenderOptions, PreviewTheme, PreviewViewport, ReadingPreset,
        TypographyConfig, render_live_typography_preview,
    },
    settings::SavedTypographyPreset,
};
use gpui_kit::{
    assets::IconName as I,
    component::{
        ActiveTheme as _, Disableable as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        input::{Editor, EditorState, Input, InputEvent, InputState},
        scroll::Scrollbar,
        switch::Switch,
    },
    prelude::FluentBuilder,
    *,
};
use std::{rc::Rc, time::Duration};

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
    preview_gen: u64,
    last_window_title: String,
    title_bar_view: Entity<CachedWindowTitleBar>,
    name_input: Entity<InputState>,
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

fn viewport_caption(viewport: PreviewViewport) -> &'static str {
    match viewport {
        PreviewViewport::Paperwhite => "Paperwhite · 1264×1680",
        PreviewViewport::Scribe => "Scribe · 1860×2480",
        PreviewViewport::Basic => "Basic · 1072×1448",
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
            cx.subscribe_in(&css_editor, window, |this, _, event, _, cx| {
                if this.syncing_inputs {
                    return;
                }
                if matches!(event, InputEvent::Change | InputEvent::Blur) {
                    let raw = this.css_editor.read(cx).value().to_string();
                    if this.config.custom_css != raw {
                        let was_noop = this.config.is_noop();
                        this.config.custom_css = raw;
                        this.dirty = true;
                        let debounce = matches!(event, InputEvent::Change);
                        this.schedule_preview_render(debounce, cx);
                        if was_noop != this.config.is_noop() {
                            cx.notify();
                        }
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
            preview_gen: 0,
            last_window_title: initial_title,
            title_bar_view,
            name_input,
            css_editor,
            preview_view,
            editor_scroll: ScrollHandle::new(),
            preview_scroll: ScrollHandle::new(),
            focus,
            _subscriptions: subscriptions,
        };
        win.schedule_preview_render(false, cx);
        win
    }

    pub fn clear_resources(&mut self, cx: &mut Context<Self>) {
        self.preview_gen = self.preview_gen.wrapping_add(1);
        self.preview_view
            .update(cx, |view, cx| view.set_image(None, cx));
    }

    fn notify_parent_closed(&self, cx: &mut Context<Self>) {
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
        self.syncing_inputs = true;
        self.name_input
            .update(cx, |input, cx| input.set_value(name, window, cx));
        self.css_editor
            .update(cx, |editor, cx| editor.set_value(css, window, cx));
        self.syncing_inputs = false;
        self.schedule_preview_render(false, cx);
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

    fn sync_window_title(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let raw_name = self.name_input.read(cx).value();
        let next = format_preset_title(&raw_name, self.is_new);
        if self.last_window_title != next {
            self.last_window_title = next.clone();
            self.title_bar_view
                .update(cx, |bar, cx| bar.set_title(next.clone(), cx));
            window.set_window_title(&next);
        }
    }

    fn schedule_preview_render(&mut self, debounce: bool, cx: &mut Context<Self>) {
        self.preview_gen = self.preview_gen.wrapping_add(1);
        let generation = self.preview_gen;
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
        cx.spawn(async move |this, cx| {
            if debounce {
                cx.background_executor()
                    .timer(Duration::from_millis(45))
                    .await;
                let still_current = this
                    .read_with(cx, |win, _| win.preview_gen == generation)
                    .unwrap_or(false);
                if !still_current {
                    return;
                }
            }
            let image = cx
                .background_executor()
                .spawn(async move {
                    let rgb = render_live_typography_preview(&cfg, &opts);
                    rgb_to_render_image(&rgb)
                })
                .await;
            let _ = this.update(cx, |win, cx| {
                if win.preview_gen != generation {
                    cx.drop_image(image, None);
                    return;
                }
                win.preview_view
                    .update(cx, |view, cx| view.set_image(Some(image), cx));
            });
        })
        .detach();
    }

    fn refresh_preview(&mut self, cx: &mut Context<Self>) {
        self.schedule_preview_render(false, cx);
    }

    fn resolved_name(&self, cx: &App) -> String {
        let trimmed = self.name_input.read(cx).value().trim().to_owned();
        if trimmed.is_empty() {
            "Untitled preset".to_owned()
        } else {
            trimmed
        }
    }

    fn commit_to_parent(&mut self, cx: &mut Context<Self>) {
        self.config.custom_css = self.css_editor.read(cx).value().to_string();
        let preset = SavedTypographyPreset {
            id: self.preset_id.clone(),
            name: self.resolved_name(cx),
            typography: self.config.clone(),
        };
        let assign_book = self.assign_to_book_id.take();
        let _ = self.parent.update(cx, |app, cx| {
            app.upsert_typography_preset(preset, assign_book, cx);
        });
        self.is_new = false;
        self.dirty = false;
        self.saved_once = true;
    }

    pub(super) fn auto_save_on_close(&mut self, cx: &mut Context<Self>) {
        if self.discarding || self.saved_once {
            return;
        }
        self.config.custom_css = self.css_editor.read(cx).value().to_string();
        let has_name = !self.name_input.read(cx).value().trim().is_empty();
        // If brand new with no name and default no-op config, don't save a blank preset.
        if self.is_new && !has_name && self.config.is_noop() {
            return;
        }
        if self.dirty || self.is_new {
            self.commit_to_parent(cx);
        }
    }

    fn save_and_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.commit_to_parent(cx);
        self.clear_resources(cx);
        self.notify_parent_closed(cx);
        window.remove_window();
    }

    fn cancel_and_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.discarding = true;
        self.clear_resources(cx);
        self.notify_parent_closed(cx);
        window.remove_window();
    }

    fn delete_and_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.discarding = true;
        let id = self.preset_id.clone();
        let _ = self.parent.update(cx, |app, cx| {
            app.delete_typography_preset(&id, cx);
        });
        self.clear_resources(cx);
        self.notify_parent_closed(cx);
        window.remove_window();
    }

    fn set_template(&mut self, preset: ReadingPreset, cx: &mut Context<Self>) {
        let kept_css = self.css_editor.read(cx).value().to_string();
        let mut next = TypographyConfig::from_preset(preset);
        next.custom_css = kept_css;
        if self.config != next {
            self.config = next;
            self.dirty = true;
            self.refresh_preview(cx);
            cx.notify();
        }
    }

    fn set_line_height(&mut self, pct: u16, cx: &mut Context<Self>) {
        if self.config.line_height_pct != pct {
            self.config.line_height_pct = pct;
            self.dirty = true;
            self.refresh_preview(cx);
            cx.notify();
        }
    }

    fn set_justify(&mut self, justify: Option<bool>, cx: &mut Context<Self>) {
        if self.config.justify_text != justify {
            self.config.justify_text = justify;
            self.dirty = true;
            self.refresh_preview(cx);
            cx.notify();
        }
    }

    fn set_para_indent(&mut self, pct: u16, cx: &mut Context<Self>) {
        if self.config.paragraph_indent_pct != pct {
            self.config.paragraph_indent_pct = pct;
            self.dirty = true;
            self.refresh_preview(cx);
            cx.notify();
        }
    }

    fn set_para_spacing(&mut self, pct: u16, cx: &mut Context<Self>) {
        if self.config.paragraph_spacing_pct != pct {
            self.config.paragraph_spacing_pct = pct;
            self.dirty = true;
            self.refresh_preview(cx);
            cx.notify();
        }
    }

    fn toggle_drop_caps(&mut self, cx: &mut Context<Self>) {
        self.config.drop_caps = !self.config.drop_caps;
        self.dirty = true;
        self.refresh_preview(cx);
        cx.notify();
    }

    fn set_letter_spacing(&mut self, ms: u16, cx: &mut Context<Self>) {
        if self.config.letter_spacing_milli_em != ms {
            self.config.letter_spacing_milli_em = ms;
            self.dirty = true;
            self.refresh_preview(cx);
            cx.notify();
        }
    }

    fn set_code_scale(&mut self, pct: u16, cx: &mut Context<Self>) {
        if self.config.code_font_scale_pct != pct {
            self.config.code_font_scale_pct = pct;
            self.dirty = true;
            self.refresh_preview(cx);
            cx.notify();
        }
    }

    fn reset_defaults(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.config = TypographyConfig::default();
        self.syncing_inputs = true;
        self.css_editor
            .update(cx, |editor, cx| editor.set_value(String::new(), window, cx));
        self.syncing_inputs = false;
        self.dirty = true;
        self.refresh_preview(cx);
        cx.notify();
    }

    fn set_viewport(&mut self, viewport: PreviewViewport, cx: &mut Context<Self>) {
        if self.viewport != viewport {
            self.viewport = viewport;
            self.refresh_preview(cx);
            cx.notify();
        }
    }

    fn set_preview_theme(&mut self, theme: PreviewTheme, cx: &mut Context<Self>) {
        if self.preview_theme != theme {
            self.preview_theme = theme;
            self.refresh_preview(cx);
            cx.notify();
        }
    }

    fn set_font_scale_pct(&mut self, pct: u16, cx: &mut Context<Self>) {
        if self.font_scale_pct != pct {
            self.font_scale_pct = pct;
            self.refresh_preview(cx);
            cx.notify();
        }
    }

    fn set_use_book_excerpt(&mut self, use_excerpt: bool, cx: &mut Context<Self>) {
        if self.use_book_excerpt != use_excerpt {
            self.use_book_excerpt = use_excerpt;
            self.refresh_preview(cx);
            cx.notify();
        }
    }
}

impl Render for PresetEditorWindow {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.theme().colors;
        let cfg = &self.config;
        let active_preset = cfg.preset;
        let active_viewport = self.viewport;
        let active_theme = self.preview_theme;
        let active_font_scale = self.font_scale_pct;
        let has_book_excerpt = self.book_excerpt.is_some();
        let use_book_excerpt = self.use_book_excerpt;
        let excerpt_caption = self.book_excerpt.as_ref().and_then(|ex| {
            let book = ex.book_title.trim();
            let chapter = ex.chapter_title.trim();
            match (book.is_empty(), chapter.is_empty()) {
                (false, false) => Some(format!("{book} · {chapter}")),
                (false, true) => Some(book.to_owned()),
                (true, false) => Some(chapter.to_owned()),
                (true, true) => None,
            }
        });

        type PillAction = Box<dyn Fn(&mut PresetEditorWindow, &mut Context<PresetEditorWindow>)>;
        let pill = |id: &'static str, label: SharedString, selected: bool, on_click: PillAction| {
            div()
                .id(id)
                .h(px(26.))
                .px_2p5()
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
                .on_click(cx.listener(move |this, _, _, cx| on_click(this, cx)))
                .child(label)
        };

        let template_pills: Vec<_> = ReadingPreset::all()
            .iter()
            .copied()
            .map(|preset| {
                let id: &'static str = match preset {
                    ReadingPreset::Publisher => "pe-tpl-publisher",
                    ReadingPreset::Novel => "pe-tpl-novel",
                    ReadingPreset::Modern => "pe-tpl-modern",
                    ReadingPreset::Compact => "pe-tpl-compact",
                    ReadingPreset::Accessible => "pe-tpl-accessible",
                    ReadingPreset::Technical => "pe-tpl-technical",
                };
                pill(
                    id,
                    preset.label().into(),
                    active_preset == preset,
                    Box::new(move |this, cx| this.set_template(preset, cx)),
                )
            })
            .collect();

        let align_pills = [
            pill(
                "pe-align-auto",
                "Auto".into(),
                cfg.justify_text.is_none(),
                Box::new(|this, cx| this.set_justify(None, cx)),
            ),
            pill(
                "pe-align-justify",
                "Justify".into(),
                cfg.justify_text == Some(true),
                Box::new(|this, cx| this.set_justify(Some(true), cx)),
            ),
            pill(
                "pe-align-left",
                "Left".into(),
                cfg.justify_text == Some(false),
                Box::new(|this, cx| this.set_justify(Some(false), cx)),
            ),
        ];

        const LH_OPTIONS: [(&str, &str, u16); 6] = [
            ("pe-lh-auto", "Auto", 0),
            ("pe-lh-132", "1.32×", 132),
            ("pe-lh-150", "1.5×", 150),
            ("pe-lh-165", "1.65×", 165),
            ("pe-lh-175", "1.75×", 175),
            ("pe-lh-200", "2.0×", 200),
        ];
        let mut lh_pills: Vec<_> = LH_OPTIONS
            .into_iter()
            .map(|(id, label, pct)| {
                pill(
                    id,
                    label.into(),
                    cfg.line_height_pct == pct,
                    Box::new(move |this, cx| this.set_line_height(pct, cx)),
                )
            })
            .collect();
        if !LH_OPTIONS.iter().any(|(_, _, v)| *v == cfg.line_height_pct) {
            let pct = cfg.line_height_pct;
            lh_pills.push(pill(
                "pe-lh-custom",
                format!("{:.2}×", pct as f32 / 100.0).into(),
                true,
                Box::new(move |this, cx| this.set_line_height(pct, cx)),
            ));
        }

        const INDENT_OPTIONS: [(&str, &str, u16); 4] = [
            ("pe-ind-0", "0", 0),
            ("pe-ind-100", "1.0em", 100),
            ("pe-ind-120", "1.2em", 120),
            ("pe-ind-150", "1.5em", 150),
        ];
        let mut indent_pills: Vec<_> = INDENT_OPTIONS
            .into_iter()
            .map(|(id, label, pct)| {
                pill(
                    id,
                    label.into(),
                    cfg.paragraph_indent_pct == pct,
                    Box::new(move |this, cx| this.set_para_indent(pct, cx)),
                )
            })
            .collect();
        if !INDENT_OPTIONS
            .iter()
            .any(|(_, _, v)| *v == cfg.paragraph_indent_pct)
        {
            let pct = cfg.paragraph_indent_pct;
            indent_pills.push(pill(
                "pe-ind-custom",
                format!("{:.2}em", pct as f32 / 100.0).into(),
                true,
                Box::new(move |this, cx| this.set_para_indent(pct, cx)),
            ));
        }

        const SPACING_OPTIONS: [(&str, &str, u16); 4] = [
            ("pe-sp-0", "0", 0),
            ("pe-sp-20", "0.2em", 20),
            ("pe-sp-60", "0.6em", 60),
            ("pe-sp-85", "0.85em", 85),
        ];
        let mut spacing_pills: Vec<_> = SPACING_OPTIONS
            .into_iter()
            .map(|(id, label, pct)| {
                pill(
                    id,
                    label.into(),
                    cfg.paragraph_spacing_pct == pct,
                    Box::new(move |this, cx| this.set_para_spacing(pct, cx)),
                )
            })
            .collect();
        if !SPACING_OPTIONS
            .iter()
            .any(|(_, _, v)| *v == cfg.paragraph_spacing_pct)
        {
            let pct = cfg.paragraph_spacing_pct;
            spacing_pills.push(pill(
                "pe-sp-custom",
                format!("{:.2}em", pct as f32 / 100.0).into(),
                true,
                Box::new(move |this, cx| this.set_para_spacing(pct, cx)),
            ));
        }

        const TRACKING_OPTIONS: [(&str, &str, u16); 4] = [
            ("pe-ls-0", "0", 0),
            ("pe-ls-20", "+0.02em", 20),
            ("pe-ls-30", "+0.03em", 30),
            ("pe-ls-50", "+0.05em", 50),
        ];
        let mut tracking_pills: Vec<_> = TRACKING_OPTIONS
            .into_iter()
            .map(|(id, label, ms)| {
                pill(
                    id,
                    label.into(),
                    cfg.letter_spacing_milli_em == ms,
                    Box::new(move |this, cx| this.set_letter_spacing(ms, cx)),
                )
            })
            .collect();
        if !TRACKING_OPTIONS
            .iter()
            .any(|(_, _, v)| *v == cfg.letter_spacing_milli_em)
        {
            let ms = cfg.letter_spacing_milli_em;
            tracking_pills.push(pill(
                "pe-ls-custom",
                format!("+{:.3}em", ms as f32 / 1000.0).into(),
                true,
                Box::new(move |this, cx| this.set_letter_spacing(ms, cx)),
            ));
        }

        const CODE_OPTIONS: [(&str, &str, u16); 3] = [
            ("pe-code-85", "85%", 85),
            ("pe-code-92", "92%", 92),
            ("pe-code-100", "100%", 100),
        ];
        let mut code_pills: Vec<_> = CODE_OPTIONS
            .into_iter()
            .map(|(id, label, pct)| {
                pill(
                    id,
                    label.into(),
                    cfg.code_font_scale_pct == pct,
                    Box::new(move |this, cx| this.set_code_scale(pct, cx)),
                )
            })
            .collect();
        if !CODE_OPTIONS
            .iter()
            .any(|(_, _, v)| *v == cfg.code_font_scale_pct)
        {
            let pct = cfg.code_font_scale_pct;
            code_pills.push(pill(
                "pe-code-custom",
                format!("{pct}%").into(),
                true,
                Box::new(move |this, cx| this.set_code_scale(pct, cx)),
            ));
        }

        let viewport_pills: Vec<_> = PreviewViewport::all()
            .iter()
            .copied()
            .map(|vp| {
                let id: &'static str = match vp {
                    PreviewViewport::Paperwhite => "pe-vp-paperwhite",
                    PreviewViewport::Scribe => "pe-vp-scribe",
                    PreviewViewport::Basic => "pe-vp-basic",
                };
                pill(
                    id,
                    vp.label().into(),
                    active_viewport == vp,
                    Box::new(move |this, cx| this.set_viewport(vp, cx)),
                )
            })
            .collect();

        let theme_pills: Vec<_> = PreviewTheme::all()
            .iter()
            .copied()
            .map(|theme| {
                let (id, label): (&'static str, &'static str) = match theme {
                    PreviewTheme::EInkLight => ("pe-theme-light", "Light"),
                    PreviewTheme::EInkWarm => ("pe-theme-warm", "Warm"),
                    PreviewTheme::EInkDark => ("pe-theme-dark", "Dark"),
                };
                pill(
                    id,
                    label.into(),
                    active_theme == theme,
                    Box::new(move |this, cx| this.set_preview_theme(theme, cx)),
                )
            })
            .collect();

        let font_scale_pills: Vec<_> = [
            ("pe-fscale-85", "85%", 85u16),
            ("pe-fscale-100", "100%", 100),
            ("pe-fscale-115", "115%", 115),
            ("pe-fscale-130", "130%", 130),
        ]
        .into_iter()
        .map(|(id, label, pct)| {
            pill(
                id,
                label.into(),
                active_font_scale == pct,
                Box::new(move |this, cx| this.set_font_scale_pct(pct, cx)),
            )
        })
        .collect();

        let excerpt_section = if has_book_excerpt {
            let excerpt_pills = [
                pill(
                    "pe-text-excerpt",
                    "Book excerpt".into(),
                    use_book_excerpt,
                    Box::new(|this, cx| this.set_use_book_excerpt(true, cx)),
                ),
                pill(
                    "pe-text-sample",
                    "Sample prose".into(),
                    !use_book_excerpt,
                    Box::new(|this, cx| this.set_use_book_excerpt(false, cx)),
                ),
            ];
            Some(
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap_1()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(colors.muted_foreground)
                            .child("Preview text"),
                    )
                    .child(SegmentedGroup::new(excerpt_pills))
                    .when_some(excerpt_caption, |el, text| {
                        el.child(
                            div()
                                .w_full()
                                .min_w_0()
                                .px_1()
                                .text_xs()
                                .text_color(colors.muted_foreground)
                                .text_center()
                                .truncate()
                                .child(text),
                        )
                    }),
            )
        } else {
            None
        };

        let preview_group = |label: &'static str, control: SegmentedGroup| {
            div()
                .w_full()
                .flex()
                .flex_col()
                .items_center()
                .gap_1()
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(colors.muted_foreground)
                        .child(label),
                )
                .child(control)
        };

        let stacked_row = |title: &'static str, subtitle: &'static str, control: SegmentedGroup| {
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
                        .child(div().text_sm().font_weight(FontWeight::MEDIUM).child(title))
                        .child(MutedText::new(subtitle)),
                )
                .child(control)
        };

        let is_noop = cfg.is_noop();
        let is_existing = !self.is_new;

        div()
            .id("preset-editor-window")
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
                        this.cancel_and_close(window, cx);
                    }
                    "pageup" if this.focus.is_focused(window) => {
                        super::window_vlist::scroll_handle_page(&this.editor_scroll, false);
                        cx.notify();
                    }
                    "pagedown" if this.focus.is_focused(window) => {
                        super::window_vlist::scroll_handle_page(&this.editor_scroll, true);
                        cx.notify();
                    }
                    "home" if this.focus.is_focused(window) => {
                        super::window_vlist::scroll_handle_to_top(&this.editor_scroll);
                        cx.notify();
                    }
                    "end" if this.focus.is_focused(window) => {
                        super::window_vlist::scroll_handle_to_bottom(&this.editor_scroll);
                        cx.notify();
                    }
                    "up" if this.focus.is_focused(window) => {
                        super::window_vlist::scroll_handle_by(&this.editor_scroll, px(72.));
                        cx.notify();
                    }
                    "down" if this.focus.is_focused(window) => {
                        super::window_vlist::scroll_handle_by(&this.editor_scroll, px(-72.));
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
            .child(
                self.title_bar_view
                    .clone()
                    .cached(CachedWindowTitleBar::cache_style()),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .flex()
                    .overflow_hidden()
                    .child(
                        div()
                            .relative()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .min_h_0()
                            .overflow_hidden()
                            .child(
                                div()
                                    .id("preset-editor-scroll")
                                    .size_full()
                                    .overflow_y_scroll()
                                    .track_scroll(&self.editor_scroll)
                                    .px_6()
                                    .py_5()
                                    .child(
                                div()
                                    .w_full()
                                    .flex()
                                    .flex_col()
                                    .gap_5()
                                    .child(
                                        div()
                                            .w_full()
                                            .flex()
                                            .flex_col()
                                            .gap_3p5()
                                            .child(
                                                div()
                                                    .flex()
                                                    .flex_col()
                                                    .gap_1p5()
                                                    .child(
                                                        div()
                                                            .text_xs()
                                                            .font_weight(FontWeight::MEDIUM)
                                                            .text_color(colors.muted_foreground)
                                                            .child("Preset name"),
                                                    )
                                                    .child(Input::new(&self.name_input)),
                                            )
                                            .child(
                                                div()
                                                    .flex()
                                                    .flex_col()
                                                    .items_start()
                                                    .gap_1p5()
                                                    .child(
                                                        div()
                                                            .text_xs()
                                                            .font_weight(FontWeight::MEDIUM)
                                                            .text_color(colors.muted_foreground)
                                                            .child("Starting template"),
                                                    )
                                                    .child(
                                                        SegmentedGroup::new(template_pills).wrap(),
                                                    )
                                                    .child(MutedText::new(
                                                        active_preset.description(),
                                                    )),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .w_full()
                                            .rounded_lg()
                                            .border_1()
                                            .border_color(colors.border)
                                            .bg(colors.background)
                                            .flex()
                                            .flex_col()
                                            .child(stacked_row(
                                                "Line height",
                                                "Vertical spacing between lines of body text",
                                                SegmentedGroup::new(lh_pills).wrap(),
                                            ))
                                            .child(SettingRow::new(
                                                "Paragraph alignment",
                                                "Override book justification or keep publisher style",
                                                SegmentedGroup::new(align_pills),
                                            ))
                                            .child(stacked_row(
                                                "Paragraph indent",
                                                "First-line indentation at the start of each paragraph",
                                                SegmentedGroup::new(indent_pills).wrap(),
                                            ))
                                            .child(stacked_row(
                                                "Paragraph spacing",
                                                "Vertical gap added below each paragraph",
                                                SegmentedGroup::new(spacing_pills).wrap(),
                                            ))
                                            .child(SettingRow::new(
                                                "Chapter drop caps",
                                                "Style the first letter of each chapter's opening paragraph as a 3-line drop cap",
                                                Switch::new("pe-drop-caps")
                                                    .checked(cfg.drop_caps)
                                                    .color(colors.primary)
                                                    .accessibility_label("Chapter drop caps")
                                                    .on_change(cx.listener(|this, _, _, cx| {
                                                        this.toggle_drop_caps(cx)
                                                    })),
                                            ))
                                            .child(stacked_row(
                                                "Letter spacing",
                                                "Extra horizontal tracking between characters to improve readability",
                                                SegmentedGroup::new(tracking_pills).wrap(),
                                            ))
                                            .child(stacked_row(
                                                "Code font size",
                                                "Scale of monospace code blocks and inline code relative to body text",
                                                SegmentedGroup::new(code_pills).wrap(),
                                            ))
                                            .child(
                                                div()
                                                    .p_4()
                                                    .flex()
                                                    .flex_col()
                                                    .gap_2()
                                                    .child(
                                                        div()
                                                            .text_sm()
                                                            .font_weight(FontWeight::MEDIUM)
                                                            .child("Custom CSS"),
                                                    )
                                                    .child(
                                                        Editor::new(&self.css_editor)
                                                            .h(px(160.))
                                                            .w_full()
                                                            .overflow_hidden()
                                                            .bordered(true)
                                                            .aria_label("Custom CSS"),
                                                    )
                                                    .child(MutedText::new(
                                                        "Applied on top of the book's styles and the overrides above (e.g. p { hyphens: auto; }).",
                                                    )),
                                            ),
                                    ),
                                ),
                            )
                            .child(
                                div().absolute().inset_0().child(
                                    Scrollbar::vertical(&self.editor_scroll)
                                        .id("preset-editor-scrollbar")
                                        .viewport_from_layout(),
                                ),
                            ),
                    )
                    .child(
                        div()
                            .relative()
                            .w(px(300.))
                            .h_full()
                            .min_h_0()
                            .flex_shrink_0()
                            .overflow_hidden()
                            .border_l_1()
                            .border_color(colors.border)
                            .bg(colors.secondary)
                            .child(
                                div()
                                    .id("preset-preview-scroll")
                                    .size_full()
                                    .overflow_y_scroll()
                                    .track_scroll(&self.preview_scroll)
                                    .p_4()
                                    .child(
                                div()
                                    .w_full()
                                    .flex()
                                    .flex_col()
                                    .items_center()
                                    .gap_3()
                                    .child(
                                        div()
                                            .w_full()
                                            .flex()
                                            .flex_col()
                                            .items_center()
                                            .gap_0p5()
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(colors.foreground)
                                                    .child("Live Kindle preview"),
                                            )
                                            .child(
                                                div()
                                                    .w_full()
                                                    .min_w_0()
                                                    .text_xs()
                                                    .text_color(colors.muted_foreground)
                                                    .text_center()
                                                    .truncate()
                                                    .child(format!(
                                                        "{} · {}",
                                                        viewport_caption(active_viewport),
                                                        active_theme.label()
                                                    )),
                                            ),
                                    )
                                    .child(
                                        self.preview_view
                                            .clone()
                                            .cached(CachedTypographyPreviewView::cache_style()),
                                    )
                                    .child(preview_group(
                                        "Device viewport",
                                        SegmentedGroup::new(viewport_pills),
                                    ))
                                    .child(preview_group(
                                        "E-Ink theme",
                                        SegmentedGroup::new(theme_pills),
                                    ))
                                    .child(preview_group(
                                        "Font size",
                                        SegmentedGroup::new(font_scale_pills),
                                    ))
                                    .when_some(excerpt_section, |col, section| col.child(section)),
                                ),
                            )
                            .child(
                                div().absolute().inset_0().child(
                                    Scrollbar::vertical(&self.preview_scroll)
                                        .id("preset-preview-scrollbar")
                                        .viewport_from_layout(),
                                ),
                            ),
                    ),
            )
            .child(
                div()
                    .px_6()
                    .py_3()
                    .flex_shrink_0()
                    .border_t_1()
                    .border_color(colors.border)
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                Button::new("pe-reset")
                                    .outline()
                                    .small()
                                    .label("Reset")
                                    .disabled(is_noop)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.reset_defaults(window, cx)
                                    })),
                            )
                            .when(is_existing, |bar| {
                                bar.child(
                                    Button::new("pe-delete")
                                        .ghost()
                                        .small()
                                        .icon(I::Trash)
                                        .label("Delete")
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.delete_and_close(window, cx)
                                        })),
                                )
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                Button::new("pe-cancel")
                                    .outline()
                                    .label("Cancel")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.cancel_and_close(window, cx)
                                    })),
                            )
                            .child(
                                Button::new("pe-save")
                                    .primary()
                                    .label("Save preset")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.save_and_close(window, cx)
                                    })),
                            ),
                    ),
            )
    }
}
