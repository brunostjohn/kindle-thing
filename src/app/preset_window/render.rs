use super::PresetEditorWindow;
use crate::app::components::CachedWindowTitleBar;
use gpui_kit::{
    assets::IconName as I,
    component::{
        ActiveTheme as _, Disableable as _, Sizable as _, ThemeColor,
        button::{Button, ButtonVariants as _},
    },
    prelude::FluentBuilder,
    *,
};

pub(super) type PillAction = Box<dyn Fn(&mut PresetEditorWindow, &mut Context<PresetEditorWindow>)>;

pub(super) fn render_pill(
    id: &'static str,
    label: SharedString,
    selected: bool,
    colors: ThemeColor,
    on_click: PillAction,
    cx: &mut Context<PresetEditorWindow>,
) -> Stateful<Div> {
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
}

impl PresetEditorWindow {
    fn render_footer(&self, colors: ThemeColor, cx: &mut Context<Self>) -> Div {
        let is_noop = self.config.is_noop();
        let is_existing = !self.is_new;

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
                            .on_click(
                                cx.listener(|this, _, window, cx| this.reset_defaults(window, cx)),
                            ),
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
                    .child(Button::new("pe-cancel").outline().label("Cancel").on_click(
                        cx.listener(|this, _, window, cx| this.cancel_and_close(window, cx)),
                    ))
                    .child(
                        Button::new("pe-save")
                            .primary()
                            .label("Save preset")
                            .on_click(
                                cx.listener(|this, _, window, cx| this.save_and_close(window, cx)),
                            ),
                    ),
            )
    }
}

impl Render for PresetEditorWindow {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.theme().colors;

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
                        crate::app::window_vlist::scroll_handle_page(&this.editor_scroll, false);
                        cx.notify();
                    }
                    "pagedown" if this.focus.is_focused(window) => {
                        crate::app::window_vlist::scroll_handle_page(&this.editor_scroll, true);
                        cx.notify();
                    }
                    "home" if this.focus.is_focused(window) => {
                        crate::app::window_vlist::scroll_handle_to_top(&this.editor_scroll);
                        cx.notify();
                    }
                    "end" if this.focus.is_focused(window) => {
                        crate::app::window_vlist::scroll_handle_to_bottom(&this.editor_scroll);
                        cx.notify();
                    }
                    "up" if this.focus.is_focused(window) => {
                        crate::app::window_vlist::scroll_handle_by(&this.editor_scroll, px(72.));
                        cx.notify();
                    }
                    "down" if this.focus.is_focused(window) => {
                        crate::app::window_vlist::scroll_handle_by(&this.editor_scroll, px(-72.));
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
                    .child(self.render_editor_pane(colors, cx))
                    .child(self.render_preview_pane(colors, cx)),
            )
            .child(self.render_footer(colors, cx))
    }
}
