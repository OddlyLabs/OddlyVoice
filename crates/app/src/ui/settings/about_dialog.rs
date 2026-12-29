use super::*;
use gpui_kit::{
    base::{Dialog, DialogPopup},
    component::Icon,
};
use std::time::Instant;

pub(super) struct AboutDialog {
    focus: FocusHandle,
    previous: Option<FocusHandle>,
    opened: Instant,
}

const MARK: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round"><path d="M3 13 4 5Q4 3 6 4L10 7Q12 6 14 7L18 4Q20 3 20 5L21 13Q22 20 12 20T3 13Z"/><path d="M9 12v2m6-2v2"/></svg>"#;

impl SettingsView {
    pub(super) fn open_about(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.about_dialog.is_some() {
            return;
        }
        let focus = cx.focus_handle();
        let previous = w.focused(cx);
        w.focus(&focus, cx);
        self.about_dialog = Some(AboutDialog {
            focus,
            previous,
            opened: Instant::now(),
        });
        cx.notify();
    }

    fn close_about(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if let Some(state) = self.about_dialog.take() {
            if let Some(previous) = state.previous {
                w.focus(&previous, cx);
            } else {
                w.blur(cx);
            }
            cx.notify();
        }
    }

    pub(super) fn render_about_dialog(
        &self,
        state: &AboutDialog,
        ui: QTheme,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Dialog {
        let viewport = w.viewport_size();
        let scale = ui
            .ui_scale()
            .min((f32::from(viewport.width) - 32.) / 384.)
            .min((f32::from(viewport.height) - 32.) / 404.);
        let ui = ui.with_ui_scale(scale);
        let t = motion::ease_emphasized(motion::progress(
            state.opened,
            motion::DURATION_BASE_MS,
            cx.reduce_motion(),
        ));
        if t < 1. && self.window_visible {
            w.request_animation_frame();
        }
        let (src, logo_size) = crate::assets::brand_logo(
            if ui.is_dark() {
                crate::assets::LogoVariant::FullDark
            } else {
                crate::assets::LogoVariant::FullLight
            },
            self.logo_frame,
            f32::from(ui.s(72.)),
            w,
            cx,
        );
        let pattern = div()
            .absolute()
            .inset_0()
            .text_color(ui.text())
            .opacity(if ui.is_dark() { 0.056 } else { 0.036 })
            .children((0..9).flat_map(|y| {
                (0..10).map(move |x| {
                    div()
                        .absolute()
                        .left(ui.s((x * 44 + (y % 2) * 22) as f32))
                        .top(px((y * 50 + 34 - x * 8) as f32 * scale))
                        .child(Icon::default().data(MARK).size(ui.s(16.)))
                })
            }));
        let details = [
            ("版本", updater::current_version()),
            ("提交", env!("OV_COMMIT")),
            ("构建日期", env!("OV_BUILD_DATE")),
        ];
        let card = DialogPopup::new()
            .relative()
            .overflow_hidden()
            .w(ui.s(384.))
            .h(ui.s(404.))
            .top(ui.s((1. - t) * 8.))
            .rounded(ui.s(13.))
            .bg(ui.role("bg-elevated"))
            .border_1()
            .border_color(ui.border())
            .shadow_xl()
            .opacity(t)
            .child(pattern)
            .child(
                column()
                    .relative()
                    .size_full()
                    .items_center()
                    .pt(ui.s(42.))
                    .pb(ui.s(20.))
                    .text_color(ui.text())
                    .line_height(ui.fs(20.))
                    .child(
                        div()
                            .size(px(logo_size))
                            .rounded(px(logo_size * 0.225))
                            .shadow_md()
                            .child(img(src).size(px(logo_size))),
                    )
                    .child(
                        div()
                            .mt(ui.s(22.))
                            .text_size(ui.fs(16.))
                            .line_height(ui.fs(24.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("OddlyVoice"),
                    )
                    .child(
                        div()
                            .mt(ui.s(5.))
                            .text_color(ui.subtle())
                            .text_size(ui.fs(14.))
                            .child("说出想法，落笔成文"),
                    )
                    .child(
                        column()
                            .mt(ui.s(38.))
                            .gap(ui.s(10.))
                            .text_size(ui.fs(13.))
                            .children(details.map(|(label, value)| {
                                row()
                                    .gap(ui.fs(14.))
                                    .child(
                                        row()
                                            .w(ui.fs(74.))
                                            .justify_end()
                                            .text_color(ui.subtle())
                                            .child(label),
                                    )
                                    .child(
                                        div()
                                            .w(ui.fs(94.))
                                            .font_weight(FontWeight::MEDIUM)
                                            .child(value),
                                    )
                            })),
                    )
                    .child(div().flex_1())
                    .child(
                        div()
                            .text_size(ui.fs(11.))
                            .text_color(ui.subtle())
                            .child(concat!("Copyright © ", env!("OV_BUILD_YEAR"), " OddlyLabs")),
                    ),
            )
            .child(
                div().absolute().top(ui.s(14.)).right(ui.s(14.)).child(
                    ui.icon_button("close-about", "x", "关闭关于窗口")
                        .on_click(cx.listener(|v, _, w, cx| v.close_about(w, cx))),
                ),
            );
        Dialog::new(cx)
            .focus_handle(state.focus.clone())
            .accessibility_label("关于 OddlyVoice")
            .backdrop(div().size_full().occlude().bg(hsla(0., 0., 0., 0.54 * t)))
            .popup(card)
            .on_close(cx.listener(|v, _, w, cx| v.close_about(w, cx)))
    }
}
