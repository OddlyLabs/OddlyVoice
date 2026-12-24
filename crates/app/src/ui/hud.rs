//! Qoder 风格底部悬浮录音胶囊（透明 DirectComposition 合成、置顶、鼠标穿透、不抢焦点、零首帧丢失）
use crate::controller::HudKind;
use crate::ui::motion::{
    self, lerp_hsla, qoder_loader_bars, qoder_mic_badge, qoder_shimmer_text,
};
use crate::ui::waveform::{overlay_shadows, qoder_live_waveform};
use crate::ui::{AppHub, HubChanged, raw_hwnd, render_provider_icon, truncate_tail};
use gpui_kit::component::ActiveTheme as _;
use gpui_kit::{
    Context, Entity, FontWeight, IntoElement, ParentElement as _, Render, Styled as _,
    Subscription, Window, div, hsla, px,
};
use oddly_platform as pf;
use qoder_design_gpui::{QThemeExt as _, icon};
use std::cell::Cell;
use std::rc::Rc;
use std::time::Instant;

pub const HUD_W: f32 = 680.0;
pub const HUD_H: f32 = 96.0;

pub struct HudView {
    hub: Entity<AppHub>,
    hwnd: Option<isize>,
    visible: bool,
    managed_overlay: bool,
    appear_start: Instant,
    vis_gen: Rc<Cell<u64>>,
    _sub: Subscription,
}

impl HudView {
    pub fn new(hub: Entity<AppHub>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self::build(hub, true, window, cx)
    }

    #[cfg(feature = "screenshots")]
    pub fn new_preview(hub: Entity<AppHub>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self::build(hub, false, window, cx)
    }

    fn build(
        hub: Entity<AppHub>,
        managed_overlay: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let hwnd = managed_overlay.then(|| raw_hwnd(window)).flatten();
        if let Some(h) = hwnd {
            pf::configure_overlay_window(h, true);
            pf::hide_window(h);
        }
        let sub = cx.subscribe_in(&hub, window, |this, hub, ev, window, cx| {
            if matches!(ev, HubChanged::Level) {
                if this.visible && hub.read(cx).hud.kind == HudKind::Listen {
                    cx.notify();
                }
                return;
            }
            if matches!(ev, HubChanged::Hud | HubChanged::Settings) {
                let show = hub.read(cx).hud.kind != HudKind::Hidden;
                if !show && !this.visible {
                    return;
                }
                // 先标脏再延后执行 Win32 ShowWindow，彻底避免 WM_SHOWWINDOW 重入导致首帧被丢弃
                cx.notify();
                this.schedule_visibility(show, window, cx);
            }
        });
        Self {
            hub,
            hwnd,
            visible: !managed_overlay,
            managed_overlay,
            appear_start: Instant::now(),
            vis_gen: Rc::new(Cell::new(0)),
            _sub: sub,
        }
    }

    fn schedule_visibility(&mut self, show: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !self.managed_overlay {
            return;
        }
        let Some(h) = self.hwnd else { return };
        if show == self.visible {
            return;
        }
        self.visible = show;
        if show {
            self.appear_start = Instant::now();
        }
        let vis_id = self.vis_gen.get().wrapping_add(1);
        self.vis_gen.set(vis_id);
        let vis_gen = self.vis_gen.clone();

        let ui_scale = cx.qoder().ui_scale().max(cx.qoder().text_scale());
        let hud_w = (HUD_W * ui_scale).clamp(HUD_W * 0.8, 1080.0);
        let hud_h = (HUD_H * ui_scale).clamp(HUD_H * 0.85, 160.0);
        window.refresh();
        window.defer(cx, move |window, _| {
            if vis_gen.get() != vis_id {
                return;
            }
            if show {
                let geom = pf::cursor_monitor_work_area().map(|wa| {
                    let scale = if wa.scale > 0.0 {
                        wa.scale
                    } else {
                        window.scale_factor() as f64
                    };
                    let pw = (hud_w as f64 * scale).round() as i32;
                    let ph = (hud_h as f64 * scale).round() as i32;
                    let x = (wa.x + (wa.w - pw as f64) / 2.0).round() as i32;
                    let y = (wa.y + wa.h - ph as f64 - 20.0 * scale).round() as i32;
                    (x, y, pw, ph)
                });
                if let Some((x, y, pw, ph)) = geom {
                    pf::position_window(h, x, y, pw, ph);
                }
                pf::show_window(h, false);
                window.resize(gpui_kit::size(px(hud_w), px(hud_h)));
                if let Some((x, y, pw, ph)) = geom {
                    pf::position_window(h, x, y, pw, ph);
                }
                pf::invalidate_window(h);
                window.refresh();
                let vis_gen_next = vis_gen.clone();
                window.on_next_frame(move |window, _| {
                    if vis_gen_next.get() != vis_id {
                        return;
                    }
                    pf::invalidate_window(h);
                    window.refresh();
                });
            } else {
                pf::hide_window(h);
            }
        });
    }
}

impl Render for HudView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let hub = self.hub.read(cx);
        if hub.hud.kind == HudKind::Hidden {
            return div().size_full();
        }

        let theme = cx.theme();
        window.set_rem_size(theme.font_size);
        let font_family = theme.font_family.clone();

        let ui = cx.qoder();
        let reduce = cx.reduce_motion();
        let hud = hub.hud.clone();
        let level = hub.level;
        let is_listen = hud.kind == HudKind::Listen;
        let levels = if is_listen {
            hub.level_history.snapshot()
        } else {
            Vec::new()
        };
        let now = Instant::now();
        let scroll = if is_listen {
            hub.level_history.scroll_fraction(now)
        } else {
            0.0
        };
        let elapsed = hub.anim_start.elapsed().as_secs_f32();

        let appear_t = motion::progress(self.appear_start, 160.0, reduce);
        let appear_ease = motion::ease_emphasized(appear_t);
        if (matches!(hud.kind, HudKind::Listen | HudKind::Wait) || appear_t < 1.0) && !reduce {
            window.request_animation_frame();
        }

        let is_err = hud.kind == HudKind::Error;
        let is_info = hud.kind == HudKind::Info;

        let spot = ui.role("bg-spotlight");
        let surface_bg = hsla(spot.h, spot.s, spot.l, 0.96);
        let breath = if is_listen && !reduce {
            0.5 + 0.5 * (elapsed * 2.6).sin()
        } else {
            0.0
        };
        let border_col = if is_err {
            ui.role("error-border")
        } else if is_listen {
            lerp_hsla(ui.role("primary-border"), ui.primary(), breath * 0.42)
        } else {
            ui.border()
        };

        let badge_sz = f32::from(ui.s(28.0));
        let icon_sz = f32::from(ui.s(15.0));
        let leading = if is_err {
            div()
                .w(px(badge_sz))
                .h(px(badge_sz))
                .rounded_full()
                .flex_shrink_0()
                .bg(ui.role("error-bg"))
                .flex()
                .items_center()
                .justify_center()
                .text_color(ui.role("error"))
                .child(icon("alert-circle-filled").size(px(icon_sz)))
        } else if is_info {
            let (bg, ink) = ui.tone(qoder_design_gpui::Tone::Info);
            div()
                .w(px(badge_sz))
                .h(px(badge_sz))
                .rounded_full()
                .flex_shrink_0()
                .bg(bg)
                .flex()
                .items_center()
                .justify_center()
                .text_color(ink)
                .child(icon("info-circle-filled").size(px(icon_sz)))
        } else if is_listen {
            qoder_mic_badge(ui, badge_sz, icon_sz, true, level, elapsed, reduce)
        } else {
            div()
                .w(px(badge_sz))
                .h(px(badge_sz))
                .rounded_full()
                .flex_shrink_0()
                .bg(ui.role("primary-bg"))
                .flex()
                .items_center()
                .justify_center()
                .child(qoder_loader_bars(
                    ui.primary(),
                    elapsed,
                    f32::from(ui.s(16.0)),
                    f32::from(ui.s(12.0)),
                    reduce,
                ))
        };

        let mut capsule = div()
            .flex()
            .items_center()
            .gap(ui.s(10.0))
            .min_h(ui.ctrl_h(46.0, 14.0))
            .max_w(ui.s(640.0))
            .pl(ui.s(9.0))
            .pr(ui.s(12.0))
            .py(ui.s(6.0))
            .rounded_full()
            .bg(surface_bg)
            .border_1()
            .border_color(border_col)
            .shadow(overlay_shadows(ui))
            .text_color(ui.text())
            .child(leading);

        if is_listen {
            capsule = capsule.child(qoder_live_waveform(
                ui,
                levels,
                true,
                scroll,
                elapsed,
                f32::from(ui.s(88.0)),
                f32::from(ui.s(26.0)),
            ));
        }

        if !hud.text.is_empty() {
            let display = truncate_tail(&hud.text, 34);
            capsule = capsule.child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_size(ui.fs(13.5))
                    .line_height(ui.fs(20.0))
                    .font_weight(if is_err {
                        FontWeight::MEDIUM
                    } else {
                        FontWeight::NORMAL
                    })
                    .text_color(if is_err { ui.role("error") } else { ui.text() })
                    .whitespace_nowrap()
                    .child(display),
            );
        } else if is_listen {
            capsule = capsule.child(
                div()
                    .min_w_0()
                    .text_size(ui.fs(13.0))
                    .text_color(ui.subtle())
                    .whitespace_nowrap()
                    .child(qoder_shimmer_text("hud-listen", "正在聆听…", ui, cx)),
            );
        } else if hud.kind == HudKind::Wait {
            capsule = capsule.child(
                div()
                    .min_w_0()
                    .text_size(ui.fs(13.0))
                    .text_color(ui.subtle())
                    .whitespace_nowrap()
                    .child(qoder_shimmer_text("hud-wait", "正在识别…", ui, cx)),
            );
        }

        if !is_err && !is_info {
            capsule = capsule.child(
                div()
                    .flex()
                    .items_center()
                    .gap(ui.s(5.0))
                    .min_h(ui.ctrl_h(24.0, 11.5))
                    .px(ui.s(8.0))
                    .rounded_full()
                    .flex_shrink_0()
                    .bg(ui.role("fill-quaternary"))
                    .border_1()
                    .border_color(ui.border())
                    .child(render_provider_icon(ui, &hud.provider_icon, 14.0))
                    .child(
                        div()
                            .text_size(ui.fs(11.5))
                            .text_color(ui.subtle())
                            .whitespace_nowrap()
                            .child(hud.provider_name.clone()),
                    ),
            );
        }

        div()
            .size_full()
            .font_family(font_family)
            .flex()
            .items_end()
            .justify_center()
            .pb(px(18.0 - (1.0 - appear_ease) * 8.0))
            .opacity(0.2 + 0.8 * appear_ease)
            .child(capsule)
    }
}
