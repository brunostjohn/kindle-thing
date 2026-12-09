use crate::{app::components::CachedWindowTitleBar, appearance};
use gpui_kit::{
    assets::IconName as I,
    component::{
        Disableable as _, Sizable as _, ThemeColor,
        button::{Button, ButtonVariants as _},
        switch::Switch,
    },
    prelude::FluentBuilder,
    *,
};
use std::rc::Rc;

pub fn format_preview_title(book_title: &str, fallback_kind: &str) -> String {
    let trimmed = book_title.trim();
    if trimmed.is_empty() {
        format!("{fallback_kind} · Preview")
    } else {
        format!("{trimmed} · Preview")
    }
}

pub fn sync_window_title<T: 'static>(
    last_window_title: &mut String,
    title_bar_view: &Entity<CachedWindowTitleBar>,
    book_title: &str,
    fallback_kind: &str,
    window: &mut Window,
    cx: &mut Context<T>,
) {
    let next = format_preview_title(book_title, fallback_kind);
    if *last_window_title != next {
        *last_window_title = next.clone();
        title_bar_view.update(cx, |bar, cx| bar.set_title(next.clone(), cx));
        window.set_window_title(&next);
    }
}

pub fn begin_request<T: 'static>(
    request_gen: &mut u64,
    loading: &mut bool,
    cx: &mut Context<T>,
) -> u64 {
    *request_gen = request_gen.wrapping_add(1);
    *loading = true;
    cx.notify();
    *request_gen
}

/// Apply an asynchronous preview error if `book_id` and `request_id` match the active request.
/// Returns `true` when the error matched and was applied.
#[allow(clippy::too_many_arguments)]
pub fn apply_preview_error<T: 'static>(
    current_book_id: &str,
    request_gen: u64,
    loading: &mut bool,
    status_hint: &mut Option<String>,
    book_id: &str,
    request_id: u64,
    message: String,
    cx: &mut Context<T>,
) -> bool {
    if current_book_id != book_id || request_id != request_gen {
        return false;
    }
    *loading = false;
    *status_hint = Some(message);
    cx.notify();
    true
}

/// Initialize shared preview-window chrome: system appearance, focus handle, title bar with
/// close button, appearance observer, and close lifecycle hook.
pub fn setup_preview_window_chrome<T: 'static>(
    initial_title: String,
    on_close: impl Fn(&mut T, &mut Context<T>) + Clone + 'static,
    get_title_bar: impl Fn(&T) -> &Entity<CachedWindowTitleBar> + 'static,
    window: &mut Window,
    cx: &mut Context<T>,
) -> (Entity<CachedWindowTitleBar>, FocusHandle, Subscription) {
    appearance::apply_system(window, cx);
    let focus = cx.focus_handle();
    focus.focus(window, cx);

    let weak_close_bar = cx.entity().downgrade();
    let on_close_bar = on_close.clone();
    let title_bar_view = cx.new(|_| {
        CachedWindowTitleBar::new(
            initial_title,
            Some(Rc::new(move |window, cx| {
                let _ = weak_close_bar.update(cx, |this, cx| {
                    on_close_bar(this, cx);
                });
                window.remove_window();
            })),
        )
    });

    let weak_theme = cx.entity().downgrade();
    let appearance_sub = window.observe_window_appearance(move |window, cx| {
        let _ = weak_theme.update(cx, |this, cx| {
            appearance::apply_system(window, cx);
            get_title_bar(this).update(cx, |_, cx| cx.notify());
            cx.notify();
        });
    });

    let weak_close = cx.entity().downgrade();
    window.on_window_should_close(cx, move |_, cx| {
        let _ = weak_close.update(cx, |this, cx| {
            on_close(this, cx);
        });
        true
    });

    (title_bar_view, focus, appearance_sub)
}

pub fn tools_bar_shell(colors: ThemeColor) -> Div {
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
}

pub fn toolbar_label(text: impl Into<SharedString>, colors: ThemeColor) -> Div {
    div()
        .text_xs()
        .font_weight(FontWeight::MEDIUM)
        .text_color(colors.muted_foreground)
        .child(text.into())
}

pub fn toolbar_labeled_control(
    label: &'static str,
    control: impl IntoElement,
    colors: ThemeColor,
) -> Div {
    div()
        .flex()
        .items_center()
        .gap_2()
        .child(toolbar_label(label, colors))
        .child(control)
}

#[allow(clippy::too_many_arguments)]
pub fn toolbar_switch<T: 'static>(
    id: &'static str,
    label: &'static str,
    checked: bool,
    disabled: bool,
    accessibility_label: &'static str,
    colors: ThemeColor,
    on_toggle: impl Fn(&mut T, &mut Context<T>) + 'static,
    cx: &mut Context<T>,
) -> Div {
    toolbar_labeled_control(
        label,
        Switch::new(id)
            .small()
            .checked(checked)
            .disabled(disabled)
            .color(colors.primary)
            .accessibility_label(accessibility_label)
            .on_change(cx.listener(move |this, _, _, cx| on_toggle(this, cx))),
        colors,
    )
}

pub fn toolbar_pill<T: 'static>(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    selected: bool,
    enabled: bool,
    colors: ThemeColor,
    on_click: impl Fn(&mut T, &mut Context<T>) + 'static,
    cx: &mut Context<T>,
) -> Stateful<Div> {
    div()
        .id(id.into())
        .h(px(22.))
        .px_2()
        .rounded(px(5.))
        .flex()
        .items_center()
        .text_xs()
        .font_weight(FontWeight::MEDIUM)
        .when(enabled, |el| el.cursor_pointer())
        .when(!enabled, |el| el.opacity(0.6))
        .when(selected, |el| {
            el.bg(colors.background).text_color(colors.foreground)
        })
        .when(!selected, |el| {
            el.text_color(colors.muted_foreground).when(enabled, |h| {
                h.hover(move |s| s.text_color(colors.foreground))
            })
        })
        .when(enabled, |el| {
            el.on_click(cx.listener(move |this, _, _, cx| on_click(this, cx)))
        })
        .child(label.into())
}

#[allow(clippy::too_many_arguments)]
pub fn toolbar_stepper<T: 'static>(
    dec_id: &'static str,
    reset_id: &'static str,
    inc_id: &'static str,
    value_label: String,
    min_label_w: Pixels,
    dec_tooltip: &'static str,
    reset_tooltip: &'static str,
    inc_tooltip: &'static str,
    dec_disabled: bool,
    reset_disabled: bool,
    inc_disabled: bool,
    on_dec: impl Fn(&mut T, &mut Context<T>) + 'static,
    on_reset: impl Fn(&mut T, &mut Context<T>) + 'static,
    on_inc: impl Fn(&mut T, &mut Context<T>) + 'static,
    cx: &mut Context<T>,
) -> Div {
    div()
        .flex()
        .items_center()
        .gap_1()
        .child(
            Button::new(dec_id)
                .outline()
                .small()
                .icon(I::Minus)
                .tooltip(dec_tooltip)
                .disabled(dec_disabled)
                .on_click(cx.listener(move |this, _, _, cx| on_dec(this, cx))),
        )
        .child(
            Button::new(reset_id)
                .ghost()
                .small()
                .compact()
                .min_w(min_label_w)
                .label(value_label)
                .tooltip(reset_tooltip)
                .disabled(reset_disabled)
                .on_click(cx.listener(move |this, _, _, cx| on_reset(this, cx))),
        )
        .child(
            Button::new(inc_id)
                .outline()
                .small()
                .icon(I::Plus)
                .tooltip(inc_tooltip)
                .disabled(inc_disabled)
                .on_click(cx.listener(move |this, _, _, cx| on_inc(this, cx))),
        )
}

#[allow(clippy::too_many_arguments)]
pub fn nav_page_button<T: 'static>(
    id: &'static str,
    icon: I,
    label: &'static str,
    tooltip: Option<&'static str>,
    disabled: bool,
    on_click: impl Fn(&mut T, &mut Context<T>) + 'static,
    cx: &mut Context<T>,
) -> Button {
    let mut btn = Button::new(id)
        .outline()
        .small()
        .icon(icon)
        .label(label)
        .disabled(disabled)
        .on_click(cx.listener(move |this, _, _, cx| on_click(this, cx)));
    if let Some(tip) = tooltip {
        btn = btn.tooltip(tip);
    }
    btn
}
