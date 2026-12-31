mod about;
mod appearance;
mod audio;
mod channels;
mod compare;
mod general;
mod help;
mod history;
mod keys;
mod plugins;
mod vocabulary;

use super::*;
use gpui_kit::{Bounds, BoxShadow, canvas, fill, size};

pub(in crate::ui::settings) fn title(ui: QTheme, text: &'static str) -> Div {
    div()
        .text_size(ui.fs(18.))
        .line_height(ui.fs(28.))
        .font_weight(FontWeight::SEMIBOLD)
        .child(text)
}

pub(in crate::ui::settings) fn note(ui: QTheme, text: impl Into<gpui_kit::SharedString>) -> Div {
    div()
        .text_size(ui.fs(12.))
        .line_height(ui.fs(19.))
        .text_color(ui.subtle())
        .child(text.into())
}

pub(in crate::ui::settings) fn section(ui: QTheme, text: &'static str) -> Div {
    div()
        .mt(ui.s(12.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_size(ui.fs(14.))
        .child(text)
}

pub(in crate::ui::settings) fn settings_divider(
    ui: QTheme,
    _id: impl Into<gpui_kit::ElementId>,
) -> impl IntoElement {
    let color = ui.border();
    let dash = ui.s(3.);
    let gap = ui.s(2.);
    // Draw the dashes explicitly. A single dashed border on a zero-height box
    // is not painted by the Windows renderer.
    let line = div().w_full().h(ui.s(1.)).flex_shrink_0().child(
        canvas(
            |_, _, _| {},
            move |bounds, _, window, _| {
                let mut x = bounds.left();
                let right = bounds.right();
                while x < right {
                    window.paint_quad(fill(
                        Bounds {
                            origin: point(x, bounds.top()),
                            size: size(dash.min(right - x), bounds.size.height),
                        },
                        color,
                    ));
                    x += dash + gap;
                }
            },
        )
        .size_full(),
    );
    #[cfg(feature = "screenshots")]
    let line = line.id(_id).test_support();
    line
}

pub(in crate::ui::settings) fn settings_group(
    ui: QTheme,
    items: impl IntoIterator<Item = Div>,
) -> Div {
    let mut items = items.into_iter();
    let card = ui
        .card()
        .w_full()
        .flex_shrink_0()
        .px(ui.s(16.))
        .shadow(vec![BoxShadow {
            color: hsla(0., 0., 0., 8. / 255.),
            offset: point(px(0.), ui.s(1.)),
            blur_radius: ui.s(1.),
            spread_radius: px(0.),
            inset: false,
        }]);
    let Some(first) = items.next() else {
        return div();
    };
    items
        .enumerate()
        .fold(card.child(first), |card, (index, item)| {
            card.child(settings_divider(ui, ("settings-divider", index)))
                .child(item)
        })
}

pub(in crate::ui::settings) fn setting(
    ui: QTheme,
    name: &'static str,
    hint: impl Into<gpui_kit::SharedString>,
    control: impl IntoElement,
) -> Div {
    let hint = hint.into();
    setting_content(
        ui,
        name,
        (!hint.is_empty()).then(|| setting_note(ui, hint)),
        control,
    )
}

pub(super) fn setting_note(ui: QTheme, text: impl Into<gpui_kit::SharedString>) -> Div {
    note(ui, text)
        .line_height(ui.fs(18.))
        .text_color(ui.role("text-tertiary"))
}

pub(super) fn setting_content(
    ui: QTheme,
    name: impl IntoElement,
    hint: Option<Div>,
    control: impl IntoElement,
) -> Div {
    row()
        .w_full()
        .flex_wrap()
        .flex_shrink_0()
        .py(ui.s(14.))
        .gap(ui.s(12.))
        .child(
            column()
                .flex_1()
                .min_w(ui.s(160.))
                .max_w_full()
                .gap(ui.s(4.))
                .text_size(ui.fs(13.))
                .line_height(ui.fs(20.))
                .child(name)
                .children(hint),
        )
        .child(div().flex_shrink_0().max_w_full().child(control))
}

pub(in crate::ui::settings) fn error_banner(
    ui: QTheme,
    err: impl Into<gpui_kit::SharedString>,
) -> Div {
    row()
        .gap(ui.s(6.))
        .px(ui.s(10.))
        .py(ui.s(6.))
        .rounded(ui.s(8.))
        .bg(ui.role("error-bg"))
        .text_color(ui.role("error"))
        .text_size(ui.fs(12.5))
        .child(
            div()
                .flex_shrink_0()
                .child(icon("alert-triangle").size(ui.s(14.))),
        )
        .child(div().flex_1().min_w_0().child(err.into()))
}

pub(super) fn text_block(ui: QTheme, text: String) -> Div {
    div().w_full().line_height(ui.fs(22.)).child(text)
}

fn provider_heading(ui: QTheme, glyph: &str, name: &str) -> Div {
    row()
        .flex_1()
        .min_w(ui.s(160.))
        .max_w_full()
        .gap(ui.s(8.))
        .child(
            div()
                .flex_shrink_0()
                .child(render_provider_icon(ui, glyph, 18.)),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .font_weight(FontWeight::SEMIBOLD)
                .child(name.to_owned()),
        )
}

impl SettingsView {
    pub(in crate::ui::settings) fn switch(
        &self,
        ui: QTheme,
        name: &'static str,
        hint: &'static str,
        on: bool,
        set: fn(&mut Settings, bool),
    ) -> Div {
        let hub = self.hub.clone();
        setting(
            ui,
            name,
            hint,
            ui.switch(name, name, SwitchSize::Medium, on)
                .on_change(move |checked, _, _, cx| {
                    hub.update(cx, |h, cx| h.update_settings(cx, |s| set(s, checked)))
                }),
        )
    }

    pub(in crate::ui::settings) fn choose<
        T: Clone + PartialEq + 'static,
        L: Into<gpui_kit::SharedString>,
    >(
        &self,
        ui: QTheme,
        id: &'static str,
        label: L,
        value: T,
        choices: Vec<(T, String)>,
        set: fn(&mut Settings, T),
    ) -> impl IntoElement + use<T, L> {
        let hub = self.hub.clone();
        MenuButton::new(id)
            .label(label)
            .dropdown_caret(true)
            .h(ui.ctrl_h(28., 13.))
            .px(ui.s(12.))
            .text_size(ui.fs(13.))
            .border_color(ui.border())
            .text_color(ui.text())
            .dropdown_menu(move |mut menu, _, _| {
                for (option, label) in &choices {
                    let selected = *option == value;
                    let option = option.clone();
                    let hub = hub.clone();
                    menu = menu.item(
                        PopupMenuItem::new(label.clone())
                            .checked(selected)
                            .on_click(move |_, _, cx| {
                                hub.update(cx, |h, cx| {
                                    h.update_settings(cx, |s| set(s, option.clone()))
                                });
                            }),
                    );
                }
                menu
            })
    }
}
