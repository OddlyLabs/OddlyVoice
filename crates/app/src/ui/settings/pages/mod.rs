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

pub(in crate::ui::settings) fn setting(
    ui: QTheme,
    name: &'static str,
    hint: impl Into<gpui_kit::SharedString>,
    control: impl IntoElement,
) -> Div {
    let hint = hint.into();
    row()
        .flex_shrink_0()
        .min_h(ui.ctrl_h(48., 14.))
        .py(ui.s(9.))
        .gap(ui.s(16.))
        .border_b_1()
        .border_color(ui.role("border-quaternary"))
        .child(
            column()
                .flex_1()
                .min_w_0()
                .gap(ui.s(3.))
                .child(name)
                .when(!hint.is_empty(), |c| c.child(note(ui, hint))),
        )
        .child(control)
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
        .child(icon("alert-triangle").size(ui.s(14.)))
        .child(err.into())
}

pub(super) fn text_block(ui: QTheme, text: String) -> Div {
    div().w_full().line_height(ui.fs(22.)).child(text)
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
