use super::PresetEditorWindow;
use crate::{
    engine::typography::{PreviewTheme, PreviewViewport, ReadingPreset, TypographyConfig},
    settings::SavedTypographyPreset,
};
use gpui_kit::*;

impl PresetEditorWindow {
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

    pub(in crate::app) fn auto_save_on_close(&mut self, cx: &mut Context<Self>) {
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

    pub(super) fn save_and_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.commit_to_parent(cx);
        self.clear_resources(cx);
        self.notify_parent_closed(cx);
        window.remove_window();
    }

    pub(super) fn cancel_and_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.discarding = true;
        self.clear_resources(cx);
        self.notify_parent_closed(cx);
        window.remove_window();
    }

    pub(super) fn delete_and_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.discarding = true;
        let id = self.preset_id.clone();
        let _ = self.parent.update(cx, |app, cx| {
            app.delete_typography_preset(&id, cx);
        });
        self.clear_resources(cx);
        self.notify_parent_closed(cx);
        window.remove_window();
    }

    pub(super) fn set_template(&mut self, preset: ReadingPreset, cx: &mut Context<Self>) {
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

    pub(super) fn set_line_height(&mut self, pct: u16, cx: &mut Context<Self>) {
        if self.config.line_height_pct != pct {
            self.config.line_height_pct = pct;
            self.dirty = true;
            self.refresh_preview(cx);
            cx.notify();
        }
    }

    pub(super) fn set_justify(&mut self, justify: Option<bool>, cx: &mut Context<Self>) {
        if self.config.justify_text != justify {
            self.config.justify_text = justify;
            self.dirty = true;
            self.refresh_preview(cx);
            cx.notify();
        }
    }

    pub(super) fn set_para_indent(&mut self, pct: u16, cx: &mut Context<Self>) {
        if self.config.paragraph_indent_pct != pct {
            self.config.paragraph_indent_pct = pct;
            self.dirty = true;
            self.refresh_preview(cx);
            cx.notify();
        }
    }

    pub(super) fn set_para_spacing(&mut self, pct: u16, cx: &mut Context<Self>) {
        if self.config.paragraph_spacing_pct != pct {
            self.config.paragraph_spacing_pct = pct;
            self.dirty = true;
            self.refresh_preview(cx);
            cx.notify();
        }
    }

    pub(super) fn toggle_drop_caps(&mut self, cx: &mut Context<Self>) {
        self.config.drop_caps = !self.config.drop_caps;
        self.dirty = true;
        self.refresh_preview(cx);
        cx.notify();
    }

    pub(super) fn set_letter_spacing(&mut self, ms: u16, cx: &mut Context<Self>) {
        if self.config.letter_spacing_milli_em != ms {
            self.config.letter_spacing_milli_em = ms;
            self.dirty = true;
            self.refresh_preview(cx);
            cx.notify();
        }
    }

    pub(super) fn set_code_scale(&mut self, pct: u16, cx: &mut Context<Self>) {
        if self.config.code_font_scale_pct != pct {
            self.config.code_font_scale_pct = pct;
            self.dirty = true;
            self.refresh_preview(cx);
            cx.notify();
        }
    }

    pub(super) fn reset_defaults(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.config = TypographyConfig::default();
        let preset_val = self.config.preset;
        self.syncing_inputs = true;
        self.template_select.update(cx, |sel, cx| {
            sel.set_selected_value(&preset_val, window, cx)
        });
        self.css_editor
            .update(cx, |editor, cx| editor.set_value(String::new(), window, cx));
        self.syncing_inputs = false;
        self.dirty = true;
        self.refresh_preview(cx);
        cx.notify();
    }

    pub(super) fn set_viewport(&mut self, viewport: PreviewViewport, cx: &mut Context<Self>) {
        if self.viewport != viewport {
            self.viewport = viewport;
            self.refresh_preview(cx);
            cx.notify();
        }
    }

    pub(super) fn set_preview_theme(&mut self, theme: PreviewTheme, cx: &mut Context<Self>) {
        if self.preview_theme != theme {
            self.preview_theme = theme;
            self.refresh_preview(cx);
            cx.notify();
        }
    }

    pub(super) fn set_font_scale_pct(&mut self, pct: u16, cx: &mut Context<Self>) {
        if self.font_scale_pct != pct {
            self.font_scale_pct = pct;
            self.refresh_preview(cx);
            cx.notify();
        }
    }

    pub(super) fn set_use_book_excerpt(&mut self, use_excerpt: bool, cx: &mut Context<Self>) {
        if self.use_book_excerpt != use_excerpt {
            self.use_book_excerpt = use_excerpt;
            self.refresh_preview(cx);
            cx.notify();
        }
    }
}
