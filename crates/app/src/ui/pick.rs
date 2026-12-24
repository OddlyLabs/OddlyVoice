//! Qoder 风格多渠道流式候选浮窗（透明 DirectComposition 合成、支持按住鼠标旁定住悬停松手即选 / 紧凑声纹胶囊 / 智能避让输入框、零首帧丢失、固定顶底栏防裁切）
use crate::controller::{
    FinalizedRow, FinalizedState, HoverTarget, JevStatus, Msg, PickHistoryView, PickModel, RowState,
};
use crate::settings::PickDockEdge;
use crate::ui::motion::{
    self, lerp_hsla, qoder_loader_bars, qoder_mic_badge, qoder_shimmer_text, qoder_thinking_matrix,
};
use crate::ui::waveform::{
    overlay_shadows, qoder_kbd, qoder_live_waveform, qoder_speech_indicator,
};
use crate::ui::{
    AppHub, HubChanged, login_required_badge, raw_hwnd, render_provider_icon, truncate_tail,
};
use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    Context, Div, Entity, FontWeight, HighlightStyle, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _,
    StyledText, Subscription, Window, div, px, transparent_black,
};
use oddly_core::util::now_ms;
use oddly_platform::{self as pf, Special};
use qoder_design_gpui::{QTheme, QThemeExt as _, icon};
use std::cell::Cell;
use std::ops::Range;
use std::rc::Rc;
use std::time::Instant;
use tokio::sync::mpsc::UnboundedSender;

/// 透明浮窗四周预留给 Qoder 多层投影的完全透明外边距（零白底、不裁切阴影）
pub const SHADOW_PAD: f32 = 20.0;
pub const PICK_CARD_W: f32 = 540.0;
pub const PICK_W: f32 = PICK_CARD_W + SHADOW_PAD * 2.0;
/// 收起态：待选状态紧凑胶囊宽度
pub const CHIP_W: f32 = 268.0;
/// 收起态：录音中实时 Qoder 声纹胶囊宽度（40px 高度不挡输入框，同时可见声纹与实时转写）
pub const CHIP_REC_W: f32 = 432.0;
pub const CHIP_H: f32 = 80.0;

pub struct PickView {
    hub: Entity<AppHub>,
    hwnd: Option<isize>,
    visible: bool,
    managed_overlay: bool,
    last_geom: (i32, i32, i32, i32),
    last_expanded: bool,
    last_history_open: bool,
    last_sel_key: (bool, usize),
    last_fin_ready: bool,
    anim_gen: Rc<Cell<u64>>,
    appear_start: Instant,
    view_anim_start: Instant,
    sel_anim_start: Instant,
    fin_reveal_start: Instant,
    /// 悬停松手模式下按会话锁定的窗口左上角坐标 `(session, x, y)`，确保拖动鼠标挑选时浮窗纹丝不动
    pinned_origin: Option<(u64, i32, i32)>,
    /// 本会话最近一次上报给控制器的悬停目标，去重 mouse_move 并在会话切换/隐藏时归零
    hover_sent: Rc<Cell<Option<(u64, HoverTarget)>>>,
    _sub: Subscription,
}

/// 精确估算中英文混排换行行数（全角字符计 1.0，半角 ASCII 计 0.56，预留标点避头尾余量）
fn estimate_wrapped_lines(text: &str, max_full_cols: f32, max_lines: usize) -> f32 {
    if text.is_empty() {
        return 1.0;
    }
    let mut lines = 1usize;
    let mut col = 0.0_f32;
    for ch in text.chars() {
        if ch == '\n' {
            lines += 1;
            col = 0.0;
            continue;
        }
        let w = if ch.is_ascii() { 0.56 } else { 1.0 };
        if col + w > max_full_cols {
            lines += 1;
            col = w;
        } else {
            col += w;
        }
        if lines >= max_lines {
            return max_lines as f32;
        }
    }
    lines as f32
}

/// 从当前多渠道行中提取最有代表性的实时预览文本（用于收起录音胶囊）
fn best_recording_preview(model: &PickModel) -> &str {
    if let Some(r) = model.rows.get(model.sel)
        && !r.text.trim().is_empty()
        && !matches!(r.state, RowState::Error | RowState::Skip)
    {
        return &r.text;
    }
    model
        .rows
        .iter()
        .filter(|r| {
            !matches!(r.state, RowState::Error | RowState::Skip) && !r.text.trim().is_empty()
        })
        .max_by_key(|r| r.text.chars().count())
        .map(|r| r.text.as_str())
        .unwrap_or_default()
}

/// 将预计算好的 `(segment, changed)` 转为 GPUI 原生 `StyledText` 字节区间高亮（保留原生中英文换行）
fn build_diff_styled_text(
    text: &str,
    diff_segs: &[(String, bool)],
    highlight_color: gpui_kit::Hsla,
) -> StyledText {
    let mut ranges: Vec<(Range<usize>, HighlightStyle)> = Vec::new();
    let mut offset = 0usize;
    for (seg, changed) in diff_segs {
        let end = offset.saturating_add(seg.len());
        if end > text.len() || !text.is_char_boundary(end) {
            ranges.clear();
            break;
        }
        if *changed && end > offset {
            ranges.push((
                offset..end,
                HighlightStyle {
                    color: Some(highlight_color),
                    font_weight: Some(FontWeight::MEDIUM),
                    ..Default::default()
                },
            ));
        }
        offset = end;
    }
    let st = StyledText::new(text.to_string());
    if ranges.is_empty() {
        st
    } else {
        st.with_highlights(ranges)
    }
}

struct RenderContext {
    ui: QTheme,
    font_family: SharedString,
    dock_edge: PickDockEdge,
    fold_icon: &'static str,
    expand_icon: &'static str,
    level: f32,
    levels: Vec<f32>,
    scroll: f32,
    elapsed: f32,
    reduce: bool,
    appear_opacity: f32,
    appear_offset: f32,
    sel_ease: f32,
    fin_ease: f32,
    tx: UnboundedSender<Msg>,
}

impl PickView {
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
            pf::configure_overlay_window(h, false);
            pf::hide_window(h);
        }
        let sub = cx.subscribe_in(&hub, window, |this, hub, ev, window, cx| {
            // 20ms 音频电平帧仅触发重绘，零 PickModel 克隆、零 Win32 布局计算
            if matches!(ev, HubChanged::Level) {
                if this.visible && hub.read(cx).pick.recording {
                    cx.notify();
                }
                return;
            }
            if matches!(ev, HubChanged::Pick | HubChanged::Settings) {
                let model = hub.read(cx).pick.clone();
                if !model.visible && !this.visible {
                    return;
                }
                // 关键：先标脏再延后执行 Win32 ShowWindow/SetWindowPos，防止 WM_SHOWWINDOW 重入丢首帧
                cx.notify();
                this.schedule_sync(model, window, cx);
            }
        });
        Self {
            hub,
            hwnd,
            visible: !managed_overlay,
            managed_overlay,
            last_geom: (0, 0, 0, 0),
            last_expanded: true,
            last_history_open: false,
            last_sel_key: (false, 0),
            last_fin_ready: false,
            anim_gen: Rc::new(Cell::new(0)),
            appear_start: Instant::now(),
            view_anim_start: Instant::now(),
            sel_anim_start: Instant::now() - std::time::Duration::from_secs(2),
            fin_reveal_start: Instant::now() - std::time::Duration::from_secs(2),
            pinned_origin: None,
            hover_sent: Rc::new(Cell::new(None)),
            _sub: sub,
        }
    }

    #[allow(dead_code)]
    pub fn estimate_logical_size(model: &PickModel) -> (f32, f32) {
        Self::estimate_logical_size_scaled(model, 1.0, 1.0)
    }

    pub fn estimate_logical_size_scaled(
        model: &PickModel,
        ui_scale: f32,
        font_scale: f32,
    ) -> (f32, f32) {
        let us = ui_scale.clamp(0.75, 1.75);
        let fs = font_scale.clamp(0.75, 1.75);
        let ts = us * fs;
        if !model.expanded {
            let w = if model.recording {
                CHIP_REC_W * us.max(ts * 0.92)
            } else {
                CHIP_W * us.max(ts * 0.92)
            };
            let h = CHIP_H * us.max(ts * 0.92);
            return (w, h);
        }
        let pad2 = SHADOW_PAD * 2.0;
        let pick_w = PICK_CARD_W * us + pad2;
        let chrome = (44.0 + 38.0 + 4.0) * us.max(ts); // header + footer + borders
        let wrap_cols = |base: f32| (base / fs).max(10.0);
        if let Some(hist) = &model.history {
            let body = if hist.items.is_empty() {
                76.0 * us
            } else {
                let mut rows_h = 14.0 * us;
                for item in hist.items.iter().take(8) {
                    let lines = estimate_wrapped_lines(&item.text, wrap_cols(19.0), 3);
                    rows_h += 18.0 * us + lines * 20.0 * ts + 2.0 * us;
                }
                rows_h
            };
            return (pick_w, (pad2 + chrome + body).clamp(184.0 * us, 680.0 * us));
        }
        let mut body = 18.0 * us;
        if let Some(fin) = &model.finalized {
            let lines = estimate_wrapped_lines(&fin.text, wrap_cols(25.0), 4);
            let note_lines = if fin.note.is_empty() {
                0.0
            } else {
                estimate_wrapped_lines(&fin.note, wrap_cols(28.0), 2)
            };
            body += 56.0 * us + lines * 20.0 * ts + note_lines * 17.0 * ts;
        }
        for r in &model.rows {
            let lines = if r.state == RowState::Error {
                1.0
            } else {
                estimate_wrapped_lines(&r.text, wrap_cols(18.0), 4)
            };
            body += 24.0 * us + lines * 20.0 * ts;
        }
        (pick_w, (pad2 + chrome + body).clamp(184.0 * us, 860.0 * us))
    }

    fn schedule_sync(&mut self, model: PickModel, window: &mut Window, cx: &mut Context<Self>) {
        if !self.managed_overlay {
            return;
        }
        let Some(h) = self.hwnd else { return };

        if !model.visible {
            self.hub.read(cx).hk.set_pick_card_bounds(None);
            if self.visible {
                self.visible = false;
                self.last_geom = (0, 0, 0, 0);
                self.last_expanded = true;
                let hide_gen = self.anim_gen.get().wrapping_add(1);
                self.anim_gen.set(hide_gen);
                let anim_gen = self.anim_gen.clone();
                self.pinned_origin = None;
                self.hover_sent.set(None);
                window.defer(cx, move |_, _| {
                    if anim_gen.get() != hide_gen {
                        return;
                    }
                    pf::hide_window(h);
                });
            }
            return;
        }
        let dock_edge = self.hub.read(cx).snapshot_settings.pick_dock_edge;
        if let Some((sess, _)) = self.hover_sent.get()
            && sess != model.session
        {
            self.hover_sent.set(None);
        }

        let ui = cx.qoder();
        let (lw, lh) = Self::estimate_logical_size_scaled(&model, ui.ui_scale(), ui.font_scale());

        let wa = model
            .hover_anchor
            .and_then(|(mx, my)| pf::monitor_work_area_for_point(mx as i32, my as i32))
            .or_else(|| {
                model
                    .caret
                    .and_then(|c| pf::monitor_work_area_for_point(c.x as i32, c.y as i32))
            })
            .or_else(pf::cursor_monitor_work_area);

        let scale = wa
            .map(|w| w.scale)
            .filter(|&s| s > 0.0)
            .unwrap_or_else(|| window.scale_factor() as f64);
        let pw = (lw as f64 * scale).round() as i32;
        let desired_ph = (lh as f64 * scale).round() as i32;

        let geom = wa.map(|wa| {
            let shadow_px = (SHADOW_PAD as f64 * scale).round();
            let gap = (8.0 * scale).round();
            let max_screen_ph = (wa.h - 16.0 * scale).max(200.0 * scale);
            let mut ph = (desired_ph as f64).min(max_screen_ph);
            let max_x = (wa.x + wa.w - pw as f64).max(wa.x);

            // 「按住悬停 · 松手即选」：首次出现时悬浮在鼠标旁并立即定住坐标，后续文本换行增高时不漂移
            if model.expanded
                && let Some((mx, my)) = model.hover_anchor
            {
                let ph_i = ph.round() as i32;
                let max_y = (wa.y + wa.h - ph_i as f64).max(wa.y);
                let (x, y) = match self.pinned_origin {
                    Some((sess, px_val, py_val)) if sess == model.session => (
                        px_val,
                        py_val.clamp(wa.y.round() as i32, max_y.round() as i32),
                    ),
                    _ => {
                        let offset_x = (14.0 * scale).round();
                        let right_x = mx + offset_x - shadow_px;
                        let left_x = mx - offset_x - pw as f64 + shadow_px;
                        let raw_x = if right_x + pw as f64 <= wa.x + wa.w {
                            right_x
                        } else {
                            left_x
                        };
                        let raw_y = my - 84.0 * scale - shadow_px;
                        let x = raw_x.clamp(wa.x, max_x).round() as i32;
                        let y = raw_y.clamp(wa.y, max_y).round() as i32;
                        self.pinned_origin = Some((model.session, x, y));
                        (x, y)
                    }
                };
                return (x, y, pw, ph_i);
            }

            let (raw_x, raw_y) = if !model.expanded {
                let edge_y = match dock_edge {
                    PickDockEdge::Top => wa.y + 14.0 * scale,
                    PickDockEdge::Bottom => wa.y + wa.h - ph - 14.0 * scale,
                };
                (wa.x + (wa.w - pw as f64) / 2.0, edge_y)
            } else if let Some(c) = model.caret {
                let avail_above = (c.y - wa.y - gap + shadow_px).max(0.0);
                let avail_below = (wa.y + wa.h - (c.y + c.h) - gap + shadow_px).max(0.0);
                let y = if avail_above >= ph {
                    c.y - ph + shadow_px - gap
                } else if avail_below >= ph {
                    c.y + c.h - shadow_px + gap
                } else if avail_above >= avail_below {
                    ph = avail_above.max(200.0 * scale).min(max_screen_ph);
                    c.y - ph + shadow_px - gap
                } else {
                    ph = avail_below.max(200.0 * scale).min(max_screen_ph);
                    c.y + c.h - shadow_px + gap
                };
                (c.x - 40.0 * scale - shadow_px, y)
            } else if model.draft {
                (wa.x + (wa.w - pw as f64) / 2.0, wa.y + 40.0 * scale)
            } else {
                (
                    wa.x + (wa.w - pw as f64) / 2.0,
                    wa.y + ((wa.h - ph) * 0.28).max(24.0 * scale),
                )
            };

            let ph_i = ph.round() as i32;
            let max_y = (wa.y + wa.h - ph_i as f64).max(wa.y);
            let x = raw_x.clamp(wa.x, max_x).round() as i32;
            let y = raw_y.clamp(wa.y, max_y).round() as i32;
            (x, y, pw, ph_i)
        });

        let need_show = !self.visible;
        let prev_geom = self.last_geom;
        let expanded_changed = self.visible && self.last_expanded != model.expanded;
        let history_changed = self.visible && self.last_history_open != model.history.is_some();
        let next_sel_key = (model.sel_final, model.sel);
        if self.visible && next_sel_key != self.last_sel_key {
            self.sel_anim_start = Instant::now();
        }
        self.last_sel_key = next_sel_key;
        let fin_ready = model
            .finalized
            .as_ref()
            .is_some_and(|f| matches!(f.state, FinalizedState::Ready | FinalizedState::Skipped));
        if self.visible && fin_ready && !self.last_fin_ready {
            self.fin_reveal_start = Instant::now();
        }
        self.last_fin_ready = fin_ready;
        let need_move = geom.is_some_and(|g| g != self.last_geom);
        if let Some((gx, gy, gpw, gph)) = geom {
            self.last_geom = (gx, gy, gpw, gph);
            let pad = (SHADOW_PAD as f64 * scale).round() as i32;
            self.hub.read(cx).hk.set_pick_card_bounds(Some((
                gx + pad,
                gy + pad,
                (gx + gpw - pad).max(gx + pad),
                (gy + gph - pad).max(gy + pad),
            )));
        }
        self.last_expanded = model.expanded;
        self.last_history_open = model.history.is_some();
        if need_show {
            self.visible = true;
            self.appear_start = Instant::now();
            self.view_anim_start = Instant::now();
        } else if expanded_changed || history_changed {
            self.view_anim_start = Instant::now();
        }
        if !need_show && !need_move {
            return;
        }
        window.refresh();
        let eff_logical = geom.map(|(_, _, w_px, h_px)| {
            (
                (w_px as f64 / scale).round() as f32,
                (h_px as f64 / scale).round() as f32,
            )
        });
        let should_animate = expanded_changed && prev_geom.2 > 0 && !cx.reduce_motion();
        let anim_id = self.anim_gen.get().wrapping_add(1);
        self.anim_gen.set(anim_id);
        let anim_gen = self.anim_gen.clone();

        if should_animate && let Some(target) = geom {
            // 将展开动画起点钳制到目标显示器工作区内，避免跨屏闪跳
            let clamped_from = if let Some(wa) = wa {
                let min_x = wa.x.round() as i32;
                let max_x = ((wa.x + wa.w).round() as i32 - target.2).max(min_x);
                let min_y = wa.y.round() as i32;
                let max_y = ((wa.y + wa.h).round() as i32 - target.3).max(min_y);
                (
                    prev_geom.0.clamp(min_x, max_x),
                    prev_geom.1.clamp(min_y, max_y),
                    prev_geom.2,
                    prev_geom.3,
                )
            } else {
                prev_geom
            };
            let start = Instant::now();
            let duration_ms = motion::DURATION_BASE_MS as f64;
            let final_logical = eff_logical;
            window.defer(cx, move |window, _| {
                if anim_gen.get() != anim_id {
                    return;
                }
                if let Some((rw, rh)) = final_logical {
                    window.resize(gpui_kit::size(px(rw), px(rh)));
                }
                #[allow(clippy::too_many_arguments)]
                fn step(
                    h: isize,
                    from: (i32, i32, i32, i32),
                    to: (i32, i32, i32, i32),
                    start: Instant,
                    duration_ms: f64,
                    anim_id: u64,
                    anim_gen: Rc<Cell<u64>>,
                    window: &mut Window,
                ) {
                    if anim_gen.get() != anim_id {
                        return;
                    }
                    let t = (start.elapsed().as_secs_f64() * 1000.0 / duration_ms).clamp(0.0, 1.0);
                    let ease = motion::ease_emphasized(t as f32) as f64;
                    let lerp = |a: i32, b: i32| (a as f64 + (b - a) as f64 * ease).round() as i32;
                    let (x, y) = (lerp(from.0, to.0), lerp(from.1, to.1));
                    pf::position_window(h, x, y, to.2, to.3);
                    if t < 1.0 {
                        window.on_next_frame(move |w, _| {
                            step(h, from, to, start, duration_ms, anim_id, anim_gen, w);
                        });
                    } else {
                        pf::position_window(h, to.0, to.1, to.2, to.3);
                        pf::invalidate_window(h);
                        window.refresh();
                    }
                }
                step(
                    h,
                    clamped_from,
                    target,
                    start,
                    duration_ms,
                    anim_id,
                    anim_gen,
                    window,
                );
            });
            return;
        }

        window.defer(cx, move |window, _| {
            if anim_gen.get() != anim_id {
                return;
            }
            if need_move && let Some((x, y, w, h_px)) = geom {
                pf::position_window(h, x, y, w, h_px);
            }
            if need_show {
                pf::show_window(h, false);
            }
            if need_move || need_show {
                if let Some((rw, rh)) = eff_logical {
                    window.resize(gpui_kit::size(px(rw), px(rh)));
                }
                if let Some((x, y, w, h_px)) = geom {
                    pf::position_window(h, x, y, w, h_px);
                }
                pf::invalidate_window(h);
                window.refresh();
                let anim_gen_next = anim_gen.clone();
                window.on_next_frame(move |window, _| {
                    if anim_gen_next.get() != anim_id {
                        return;
                    }
                    pf::invalidate_window(h);
                    window.refresh();
                });
            }
        });
    }

    fn render_chip(&self, model: &PickModel, rc: &RenderContext, cx: &Context<Self>) -> Div {
        let ui = rc.ui;
        let surface = ui.surface();
        let elevated = ui.role("bg-elevated");
        let border = ui.border();
        let fg = ui.text();
        let fg_muted = ui.subtle();
        let primary = ui.primary();
        let primary_bg = ui.role("primary-bg");
        let primary_border = ui.role("primary-border");
        let fill_tertiary = ui.role("fill-tertiary");
        let ok_color = ui.role("success");
        let ok_bg = ui.role("success-bg");
        let err_color = ui.role("error");
        let err_bg = ui.role("error-bg");

        let waiting = model
            .rows
            .iter()
            .filter(|r| matches!(r.state, RowState::Listen | RowState::Wait))
            .count();
        let done_count = model
            .rows
            .iter()
            .filter(|r| r.state == RowState::Final)
            .count();
        let active_count = model
            .rows
            .iter()
            .filter(|r| r.state != RowState::Skip)
            .count();

        if model.recording {
            let preview = best_recording_preview(model);
            let is_placeholder = preview.is_empty();
            let preview_text = if is_placeholder {
                format!("聆听中 · {active_count} 路并行")
            } else {
                truncate_tail(preview, 16)
            };
            let breath = if !rc.reduce {
                0.5 + 0.5 * (rc.elapsed * 2.6).sin()
            } else {
                0.0
            };
            let chip_border = lerp_hsla(primary_border, primary, breath * 0.42);
            let tx_expand = rc.tx.clone();
            return div()
                .size_full()
                .font_family(rc.font_family.clone())
                .p(px(SHADOW_PAD))
                .pt(px(SHADOW_PAD + rc.appear_offset * 0.5))
                .opacity(rc.appear_opacity)
                .flex()
                .items_center()
                .justify_center()
                .child(
                    div()
                        .id("pick-chip")
                        .flex()
                        .items_center()
                        .gap(ui.s(10.0))
                        .w_full()
                        .min_h(ui.ctrl_h(40.0, 13.0))
                        .pl(ui.s(8.0))
                        .pr(ui.s(10.0))
                        .rounded_full()
                        .bg(surface)
                        .border_1()
                        .border_color(chip_border)
                        .shadow(overlay_shadows(ui))
                        .text_color(fg)
                        .cursor_pointer()
                        .hover(|s| s.bg(elevated))
                        .on_click(move |_, _, _| {
                            let _ = tx_expand.send(Msg::PickExpand(true));
                        })
                        .child(qoder_mic_badge(
                            ui,
                            f32::from(ui.s(26.0)),
                            f32::from(ui.s(14.0)),
                            true,
                            rc.level,
                            rc.elapsed,
                            rc.reduce,
                        ))
                        .child(qoder_live_waveform(
                            ui,
                            rc.levels.clone(),
                            true,
                            rc.scroll,
                            rc.elapsed,
                            f32::from(ui.s(82.0)),
                            f32::from(ui.s(24.0)),
                        ))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(ui.fs(13.0))
                                .text_color(if is_placeholder { fg_muted } else { fg })
                                .child(if is_placeholder {
                                    qoder_shimmer_text("pick-chip-listen", preview_text, ui, cx)
                                        .into_any_element()
                                } else {
                                    div().child(preview_text).into_any_element()
                                }),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(ui.s(3.0))
                                .min_h(ui.ctrl_h(24.0, 11.0))
                                .px(ui.s(8.0))
                                .rounded_full()
                                .flex_shrink_0()
                                .bg(fill_tertiary)
                                .text_size(ui.fs(11.0))
                                .text_color(fg_muted)
                                .child("展开")
                                .child(icon(rc.expand_icon).size(ui.s(12.0))),
                        ),
                );
        }

        let status_txt = if model.rows.is_empty() {
            "准备中"
        } else if model.jev == JevStatus::Busy {
            "评选中"
        } else if model
            .finalized
            .as_ref()
            .is_some_and(|f| f.state == FinalizedState::Busy)
        {
            "定稿中"
        } else if waiting > 0 {
            "识别中"
        } else if done_count > 0 {
            "待选择"
        } else {
            "无结果"
        };
        let is_busy_chip = matches!(status_txt, "评选中" | "定稿中" | "识别中" | "准备中");
        let detail = match status_txt {
            "待选择" => format!("{done_count} 条结果"),
            "无结果" => "点击查看".to_string(),
            _ => format!("{active_count} 路"),
        };

        let leading = if is_busy_chip {
            div()
                .w(ui.s(24.0))
                .h(ui.s(24.0))
                .rounded_full()
                .bg(primary_bg)
                .flex()
                .items_center()
                .justify_center()
                .child(qoder_thinking_matrix(
                    primary,
                    rc.elapsed,
                    f32::from(ui.s(12.0)),
                    rc.reduce,
                ))
        } else if status_txt == "待选择" {
            div()
                .w(ui.s(24.0))
                .h(ui.s(24.0))
                .rounded_full()
                .bg(ok_bg)
                .flex()
                .items_center()
                .justify_center()
                .text_color(ok_color)
                .child(icon("sparkles-filled").size(ui.s(13.0)))
        } else {
            div()
                .w(ui.s(24.0))
                .h(ui.s(24.0))
                .rounded_full()
                .bg(err_bg)
                .flex()
                .items_center()
                .justify_center()
                .text_color(err_color)
                .child(icon("alert-circle-filled").size(ui.s(13.0)))
        };

        let tx_expand = rc.tx.clone();
        div()
            .size_full()
            .font_family(rc.font_family.clone())
            .p(px(SHADOW_PAD))
            .pt(px(SHADOW_PAD + rc.appear_offset * 0.5))
            .opacity(rc.appear_opacity)
            .flex()
            .items_center()
            .justify_center()
            .child(
                div()
                    .id("pick-chip")
                    .flex()
                    .items_center()
                    .gap(ui.s(8.0))
                    .w_full()
                    .min_h(ui.ctrl_h(40.0, 13.0))
                    .pl(ui.s(8.0))
                    .pr(ui.s(12.0))
                    .rounded_full()
                    .bg(surface)
                    .border_1()
                    .border_color(border)
                    .shadow(overlay_shadows(ui))
                    .text_color(fg)
                    .cursor_pointer()
                    .hover(|s| s.bg(elevated))
                    .on_click(move |_, _, _| {
                        let _ = tx_expand.send(Msg::PickExpand(true));
                    })
                    .child(leading)
                    .child(
                        div()
                            .text_size(ui.fs(13.0))
                            .font_weight(FontWeight::MEDIUM)
                            .child(if is_busy_chip {
                                qoder_shimmer_text("pick-chip-busy", status_txt, ui, cx)
                                    .into_any_element()
                            } else {
                                div().child(status_txt).into_any_element()
                            }),
                    )
                    .child(
                        div()
                            .px(ui.s(6.0))
                            .py(ui.s(1.5))
                            .rounded_full()
                            .bg(fill_tertiary)
                            .text_size(ui.fs(11.0))
                            .text_color(fg_muted)
                            .child(detail),
                    )
                    .child(
                        div()
                            .ml_auto()
                            .text_color(fg_muted)
                            .flex()
                            .items_center()
                            .child(icon(rc.expand_icon).size(ui.s(14.0))),
                    ),
            )
    }

    fn render_history(&self, hist: &PickHistoryView, rc: &RenderContext) -> Div {
        let ui = rc.ui;
        let surface = ui.surface();
        let elevated = ui.role("bg-elevated");
        let border = ui.border();
        let fg = ui.text();
        let fg_muted = ui.subtle();
        let fg_dim = ui.role("text-tertiary");
        let primary = ui.primary();
        let primary_bg = ui.role("primary-bg");
        let primary_bg_hover = ui.role("primary-bg-hover");
        let primary_border = ui.role("primary-border");
        let action_fill = ui.role("action-fill");
        let action_text = ui.role("action-text");
        let hover_bg = ui.role("sidebar-hover");
        let fill_tertiary = ui.role("fill-tertiary");

        let mut card = div()
            .flex()
            .flex_col()
            .w_full()
            .max_h_full()
            .rounded(ui.s(16.0))
            .bg(surface)
            .border_1()
            .border_color(border)
            .shadow(overlay_shadows(ui))
            .text_color(fg)
            .overflow_hidden();

        let tx_esc = rc.tx.clone();
        let tx_fold = rc.tx.clone();
        card = card.child(
            div()
                .flex()
                .items_center()
                .flex_shrink_0()
                .gap(ui.s(8.0))
                .min_h(ui.ctrl_h(44.0, 13.0))
                .px(ui.s(14.0))
                .rounded_tl(ui.s(15.0))
                .rounded_tr(ui.s(15.0))
                .bg(elevated)
                .border_b_1()
                .border_color(border)
                .child(
                    div()
                        .w(ui.s(24.0))
                        .h(ui.s(24.0))
                        .rounded(ui.s(7.0))
                        .bg(primary_bg)
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_color(primary)
                        .child(icon("history").size(ui.s(14.0))),
                )
                .child(
                    div()
                        .text_size(ui.fs(13.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child("识别历史"),
                )
                .when(hist.enabled, |d| {
                    d.child(
                        div()
                            .px(ui.s(7.0))
                            .py(ui.s(1.5))
                            .rounded_full()
                            .bg(fill_tertiary)
                            .text_size(ui.fs(11.0))
                            .text_color(fg_muted)
                            .child(format!("最近 {} 条", hist.items.len())),
                    )
                })
                .child(
                    div()
                        .id("pick-hist-fold-top")
                        .ml_auto()
                        .w(ui.s(26.0))
                        .h(ui.s(26.0))
                        .rounded(ui.s(7.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .text_color(fg_muted)
                        .hover(|s| s.bg(hover_bg).text_color(fg))
                        .tooltip(|w, cx| Tooltip::new("收起浮窗").build(w, cx))
                        .on_click(move |_, _, _| {
                            let _ = tx_fold.send(Msg::PickExpand(false));
                        })
                        .child(icon(rc.fold_icon).size(ui.s(14.0))),
                )
                .child(
                    div()
                        .id("pick-hist-close")
                        .w(ui.s(26.0))
                        .h(ui.s(26.0))
                        .rounded(ui.s(7.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .text_color(fg_muted)
                        .hover(|s| s.bg(hover_bg).text_color(fg))
                        .tooltip(|w, cx| Tooltip::new("关闭 (Esc)").build(w, cx))
                        .on_click(move |_, _, _| {
                            let _ = tx_esc.send(Msg::PickKey(Special::Escape));
                        })
                        .child(icon("x").size(ui.s(14.0))),
                ),
        );

        if hist.items.is_empty() {
            let empty_msg = if hist.enabled {
                "暂无识别历史"
            } else {
                "识别历史未开启，可在「历史记录」页面中开启"
            };
            card = card.child(
                div()
                    .flex_1()
                    .px(ui.s(16.0))
                    .py(ui.s(26.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(ui.fs(12.5))
                    .text_color(fg_muted)
                    .child(empty_msg),
            );
        } else {
            let mut list = div()
                .id("pick-hist-scroll")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .gap(ui.s(2.0))
                .p(ui.s(6.0));
            for (i, item) in hist.items.iter().enumerate() {
                let active = i == hist.sel;
                let tx_pick = rc.tx.clone();
                let row_ease = motion::ease_emphasized(motion::stagger_progress(
                    self.view_anim_start,
                    (i as f32 * 20.0).min(100.0),
                    motion::DURATION_FAST_MS,
                    rc.reduce,
                ));
                list = list.child(
                    div()
                        .id(("pick-hist-row", i))
                        .flex()
                        .items_start()
                        .flex_shrink_0()
                        .gap(ui.s(10.0))
                        .px(ui.s(10.0))
                        .py(ui.s(8.0))
                        .mt(px((1.0 - row_ease) * 4.0))
                        .opacity(0.35 + 0.65 * row_ease)
                        .rounded(ui.s(10.0))
                        .border_1()
                        .border_color(if active {
                            primary_border
                        } else {
                            transparent_black()
                        })
                        .bg(if active {
                            primary_bg
                        } else {
                            transparent_black()
                        })
                        .cursor_pointer()
                        .hover(|s| s.bg(if active { primary_bg_hover } else { hover_bg }))
                        .on_click(move |_, _, _| {
                            let _ = tx_pick.send(Msg::PickChoose(i));
                        })
                        .child(
                            div()
                                .mt(ui.s(1.0))
                                .w(ui.s(20.0))
                                .h(ui.s(20.0))
                                .rounded(ui.s(6.0))
                                .flex_shrink_0()
                                .bg(if active { action_fill } else { fill_tertiary })
                                .text_color(if active { action_text } else { fg_muted })
                                .text_size(ui.fs(11.0))
                                .font_weight(FontWeight::MEDIUM)
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(if i < 9 {
                                    format!("{}", i + 1)
                                } else {
                                    "·".into()
                                }),
                        )
                        .child(
                            div()
                                .mt(ui.s(2.0))
                                .flex()
                                .items_center()
                                .gap(ui.s(6.0))
                                .w(ui.s(82.0))
                                .flex_shrink_0()
                                .child(render_provider_icon(ui, &item.provider_icon, 16.0))
                                .child(
                                    div()
                                        .text_size(ui.fs(12.5))
                                        .text_color(fg_muted)
                                        .truncate()
                                        .child(item.provider_name.clone()),
                                ),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(ui.fs(13.5))
                                .line_height(ui.fs(20.0))
                                .text_color(fg)
                                .child(item.text.clone()),
                        )
                        .child(
                            div()
                                .mt(ui.s(3.0))
                                .text_size(ui.fs(11.0))
                                .text_color(fg_dim)
                                .flex_shrink_0()
                                .child(format_rel_time(item.ts)),
                        ),
                );
            }
            card = card.child(list);
        }

        let tx_tab = rc.tx.clone();
        card = card.child(
            div()
                .flex()
                .items_center()
                .flex_shrink_0()
                .gap(ui.s(10.0))
                .min_h(ui.ctrl_h(38.0, 11.0))
                .px(ui.s(12.0))
                .rounded_bl(ui.s(15.0))
                .rounded_br(ui.s(15.0))
                .bg(elevated)
                .border_t_1()
                .border_color(border)
                .text_size(ui.fs(11.0))
                .text_color(fg_muted)
                .child(
                    div()
                        .id("pick-hist-back")
                        .flex()
                        .items_center()
                        .gap(ui.s(5.0))
                        .px(ui.s(6.0))
                        .py(ui.s(3.0))
                        .rounded(ui.s(6.0))
                        .cursor_pointer()
                        .hover(|s| s.bg(hover_bg).text_color(fg))
                        .on_click(move |_, _, _| {
                            let _ = tx_tab.send(Msg::PickKey(Special::Tab));
                        })
                        .child(qoder_kbd(ui, "Tab"))
                        .child("返回候选"),
                ),
        );
        div()
            .size_full()
            .font_family(rc.font_family.clone())
            .p(px(SHADOW_PAD))
            .pt(px(SHADOW_PAD + rc.appear_offset))
            .opacity(rc.appear_opacity)
            .child(card)
    }

    fn render_finalized(
        &self,
        model: &PickModel,
        fin: &FinalizedRow,
        rc: &RenderContext,
        cx: &Context<Self>,
    ) -> Div {
        let ui = rc.ui;
        let elevated = ui.role("bg-elevated");
        let border = ui.border();
        let fg = ui.text();
        let fg_muted = ui.subtle();
        let fg_dim = ui.role("text-tertiary");
        let primary = ui.primary();
        let primary_bg = ui.role("primary-bg");
        let primary_bg_hover = ui.role("primary-bg-hover");
        let primary_border = ui.role("primary-border");
        let action_fill = ui.role("action-fill");
        let action_text = ui.role("action-text");
        let ok_color = ui.role("success");
        let ok_bg = ui.role("success-bg");
        let err_color = ui.role("error");
        let warn_color = ui.role("warning");

        let selectable = matches!(fin.state, FinalizedState::Ready | FinalizedState::Skipped);
        let active = model.sel_final && selectable;
        let display_text = match fin.state {
            FinalizedState::Idle => "等待各渠道定稿后生成…".to_string(),
            FinalizedState::Busy if fin.text.is_empty() => "LLM 正在综合对比各渠道结果…".to_string(),
            _ => fin.text.clone(),
        };
        let meta_el = match fin.state {
            FinalizedState::Busy => div().child(qoder_thinking_matrix(
                primary,
                rc.elapsed,
                f32::from(ui.s(12.0)),
                rc.reduce,
            )),
            FinalizedState::Skipped => div()
                .px(ui.s(6.0))
                .py(ui.s(1.5))
                .rounded_full()
                .bg(ok_bg)
                .text_size(ui.fs(10.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(ok_color)
                .child("省 Token"),
            _ => div()
                .text_size(ui.fs(11.0))
                .text_color(fg_dim)
                .child(
                    fin.ms
                        .map(|m| format!("{:.2}s", m as f64 / 1000.0))
                        .unwrap_or_default(),
                ),
        };

        let mut body_col = div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(ui.s(3.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(ui.s(8.0))
                    .child(
                        div()
                            .text_size(ui.fs(11.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(match fin.state {
                                FinalizedState::Failed => err_color,
                                FinalizedState::Idle | FinalizedState::Busy => warn_color,
                                _ => primary,
                            })
                            .child("最终定稿"),
                    )
                    .child(div().ml_auto().child(meta_el)),
            )
            .child(
                div()
                    .text_size(ui.fs(14.0))
                    .line_height(ui.fs(20.0))
                    .text_color(match fin.state {
                        FinalizedState::Failed => err_color,
                        FinalizedState::Idle => fg_muted,
                        FinalizedState::Busy if fin.text.is_empty() => fg_muted,
                        _ => fg,
                    })
                    .child(
                        if matches!(fin.state, FinalizedState::Idle)
                            || (fin.state == FinalizedState::Busy && fin.text.is_empty())
                        {
                            qoder_shimmer_text("pick-fin-busy", display_text, ui, cx)
                                .into_any_element()
                        } else {
                            div().child(display_text).into_any_element()
                        },
                    ),
            );
        if !fin.note.is_empty() && selectable {
            body_col = body_col.child(
                div()
                    .text_size(ui.fs(11.5))
                    .text_color(fg_muted)
                    .child(fin.note.clone()),
            );
        }

        let fin_border = if active {
            lerp_hsla(primary, primary_border, rc.fin_ease)
        } else {
            border
        };
        let mut fin_card = div()
            .id("pick-final-row")
            .flex()
            .items_start()
            .gap(ui.s(10.0))
            .px(ui.s(10.0))
            .py(ui.s(9.0))
            .mt(px((1.0 - rc.fin_ease) * 4.0))
            .rounded(ui.s(11.0))
            .border_1()
            .border_color(fin_border)
            .bg(if active { primary_bg } else { elevated })
            .child(
                div()
                    .mt(ui.s(1.0))
                    .w(ui.s(22.0))
                    .h(ui.s(22.0))
                    .rounded(ui.s(7.0))
                    .flex_shrink_0()
                    .bg(if active { action_fill } else { primary_bg })
                    .text_color(if active { action_text } else { primary })
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(icon("sparkles-filled").size(ui.s(12.5))),
            )
            .child(body_col);

        if selectable {
            let tx_fin = rc.tx.clone();
            let tx_fin_hover = rc.tx.clone();
            let tx_fin_move = rc.tx.clone();
            let hover_sent_fin = self.hover_sent.clone();
            let hover_sent_fin_move = self.hover_sent.clone();
            let session = model.session;
            fin_card = fin_card
                .cursor_pointer()
                .hover(|s| s.bg(primary_bg_hover))
                .on_hover(move |hovered, window, _| {
                    let key = (session, HoverTarget::Final);
                    if *hovered {
                        if window.is_window_hovered() && hover_sent_fin.get() != Some(key) {
                            hover_sent_fin.set(Some(key));
                            let _ = tx_fin_hover
                                .send(Msg::PickHoverEnter(session, HoverTarget::Final));
                        }
                    } else if hover_sent_fin.get() == Some(key) {
                        hover_sent_fin.set(None);
                        let _ =
                            tx_fin_hover.send(Msg::PickHoverLeave(session, HoverTarget::Final));
                    }
                })
                .on_mouse_move(move |_, _, _| {
                    let key = (session, HoverTarget::Final);
                    if hover_sent_fin_move.get() != Some(key) {
                        hover_sent_fin_move.set(Some(key));
                        let _ =
                            tx_fin_move.send(Msg::PickHoverEnter(session, HoverTarget::Final));
                    }
                })
                .on_click(move |_, _, _| {
                    let _ = tx_fin.send(Msg::PickChooseFinal);
                });
        }
        div()
            .flex_shrink_0()
            .px(ui.s(8.0))
            .pt(ui.s(8.0))
            .child(fin_card)
    }

    fn render_candidates(&self, model: &PickModel, rc: &RenderContext, cx: &Context<Self>) -> Div {
        let ui = rc.ui;
        let fg = ui.text();
        let fg_muted = ui.subtle();
        let fg_dim = ui.role("text-tertiary");
        let primary = ui.primary();
        let primary_bg = ui.role("primary-bg");
        let primary_bg_hover = ui.role("primary-bg-hover");
        let primary_border = ui.role("primary-border");
        let action_fill = ui.role("action-fill");
        let action_text = ui.role("action-text");
        let hover_bg = ui.role("sidebar-hover");
        let fill_tertiary = ui.role("fill-tertiary");
        let err_color = ui.role("error");
        let err_bg = ui.role("error-bg");

        let mut list = div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(ui.s(2.0))
            .p(ui.s(6.0));
        for (i, r) in model.rows.iter().enumerate() {
            let is_err = r.state == RowState::Error;
            let is_skip = r.state == RowState::Skip;
            let interactive = !is_err && !is_skip;
            let hover_aimed = model.hover_release
                && model.hovered == Some(HoverTarget::Row(i))
                && interactive;
            let active = (!model.sel_final && i == model.sel) || hover_aimed;
            let locked_here = model.locked_pending && !model.sel_final && i == model.sel;

            let text_el = if r.state == RowState::Final && !r.diff_segs.is_empty() {
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(ui.fs(13.5))
                    .line_height(ui.fs(20.0))
                    .text_color(fg)
                    .child(build_diff_styled_text(&r.text, &r.diff_segs, primary))
            } else if is_err {
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap(ui.s(5.0))
                    .text_size(ui.fs(12.5))
                    .line_height(ui.fs(20.0))
                    .text_color(err_color)
                    .child(icon("alert-circle-filled").size(ui.s(13.0)))
                    .child(div().flex_1().min_w_0().truncate().child(r.text.clone()))
            } else {
                let is_transcribing =
                    r.text.is_empty() && matches!(r.state, RowState::Listen | RowState::Wait);
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(if is_skip { ui.fs(12.5) } else { ui.fs(13.5) })
                    .line_height(ui.fs(20.0))
                    .text_color(if is_skip {
                        fg_dim
                    } else if r.text.is_empty() {
                        fg_muted
                    } else {
                        fg
                    })
                    .child(if is_transcribing {
                        qoder_shimmer_text(("pick-row-wait", i), "正在转写…", ui, cx)
                            .into_any_element()
                    } else {
                        div().child(r.text.clone()).into_any_element()
                    })
            };

            let meta_el = if hover_aimed && model.recording {
                div()
                    .flex_shrink_0()
                    .mt(ui.s(1.0))
                    .px(ui.s(7.0))
                    .py(ui.s(2.0))
                    .rounded_full()
                    .bg(action_fill)
                    .text_size(ui.fs(10.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(action_text)
                    .child("松手上屏")
            } else if locked_here {
                div()
                    .flex_shrink_0()
                    .mt(ui.s(1.0))
                    .flex()
                    .items_center()
                    .gap(ui.s(4.0))
                    .px(ui.s(7.0))
                    .py(ui.s(2.0))
                    .rounded_full()
                    .bg(primary_bg_hover)
                    .text_size(ui.fs(10.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(primary)
                    .child(qoder_thinking_matrix(
                        primary,
                        rc.elapsed,
                        f32::from(ui.s(11.0)),
                        rc.reduce,
                    ))
                    .child("待上屏")
            } else {
                match r.state {
                    RowState::Listen => div()
                        .w(ui.s(46.0))
                        .flex_shrink_0()
                        .flex()
                        .justify_end()
                        .mt(ui.s(3.0))
                        .child(qoder_speech_indicator(
                            primary,
                            rc.level,
                            true,
                            rc.elapsed,
                            f32::from(ui.s(14.0)),
                        )),
                    RowState::Wait => div()
                        .w(ui.s(46.0))
                        .flex_shrink_0()
                        .flex()
                        .justify_end()
                        .mt(ui.s(3.0))
                        .child(qoder_loader_bars(
                            primary,
                            rc.elapsed,
                            f32::from(ui.s(18.0)),
                            f32::from(ui.s(13.0)),
                            rc.reduce,
                        )),
                    RowState::Final => div()
                        .w(ui.s(46.0))
                        .flex_shrink_0()
                        .flex()
                        .justify_end()
                        .mt(ui.s(3.0))
                        .text_size(ui.fs(11.0))
                        .text_color(fg_dim)
                        .child(
                            r.ms.map(|m| format!("{:.2}s", m as f64 / 1000.0))
                                .unwrap_or_default(),
                        ),
                    RowState::Error => div()
                        .w(ui.s(46.0))
                        .flex_shrink_0()
                        .flex()
                        .justify_end()
                        .mt(ui.s(2.0))
                        .child(
                            div()
                                .px(ui.s(6.0))
                                .py(ui.s(1.0))
                                .rounded_full()
                                .bg(err_bg)
                                .text_size(ui.fs(10.5))
                                .text_color(err_color)
                                .child("失败"),
                        ),
                    RowState::Skip => div()
                        .w(ui.s(46.0))
                        .flex_shrink_0()
                        .flex()
                        .justify_end()
                        .mt(ui.s(2.0))
                        .text_size(ui.fs(10.5))
                        .text_color(fg_dim)
                        .child("跳过"),
                }
            };

            let row_ease = motion::ease_emphasized(motion::stagger_progress(
                self.view_anim_start,
                (i as f32 * 22.0).min(110.0),
                motion::DURATION_FAST_MS,
                rc.reduce,
            ));
            let aim_breath = if hover_aimed && model.recording && !rc.reduce {
                0.5 + 0.5 * (rc.elapsed * 3.0).sin()
            } else {
                0.0
            };
            let row_border = if hover_aimed && model.recording {
                lerp_hsla(primary_border, primary, aim_breath * 0.45)
            } else if active {
                lerp_hsla(primary, primary_border, rc.sel_ease)
            } else {
                transparent_black()
            };
            let row_bg = if hover_aimed && model.recording {
                primary_bg_hover
            } else if active {
                lerp_hsla(primary_bg_hover, primary_bg, rc.sel_ease)
            } else {
                transparent_black()
            };

            let mut row_el = div()
                .id(("pick-row", i))
                .flex()
                .items_start()
                .flex_shrink_0()
                .gap(ui.s(10.0))
                .px(ui.s(10.0))
                .py(ui.s(8.0))
                .mt(px((1.0 - row_ease) * 4.0))
                .opacity(0.35 + 0.65 * row_ease)
                .rounded(ui.s(10.0))
                .border_1()
                .border_color(row_border)
                .bg(row_bg)
                .child(
                    div()
                        .mt(ui.s(1.0))
                        .w(ui.s(20.0))
                        .h(ui.s(20.0))
                        .rounded(ui.s(6.0))
                        .flex_shrink_0()
                        .bg(if active { action_fill } else { fill_tertiary })
                        .text_color(if active { action_text } else { fg_muted })
                        .text_size(ui.fs(11.0))
                        .font_weight(FontWeight::MEDIUM)
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(if i < 9 {
                            format!("{}", i + 1)
                        } else {
                            "·".into()
                        }),
                )
                .child(
                    div()
                        .mt(ui.s(2.0))
                        .flex()
                        .items_center()
                        .gap(ui.s(6.0))
                        .w(ui.s(if r.requires_login { 126.0 } else { 88.0 }))
                        .flex_shrink_0()
                        .child(render_provider_icon(ui, &r.provider_icon, 16.0))
                        .child(
                            div()
                                .text_size(ui.fs(12.5))
                                .font_weight(if active {
                                    FontWeight::MEDIUM
                                } else {
                                    FontWeight::NORMAL
                                })
                                .text_color(if !interactive { fg_muted } else { fg })
                                .truncate()
                                .child(r.provider_short.clone()),
                        )
                        .when(r.requires_login, |d| d.child(login_required_badge(ui))),
                )
                .child(text_el)
                .child(meta_el);

            if interactive {
                let tx_row = rc.tx.clone();
                let tx_hover = rc.tx.clone();
                let tx_move = rc.tx.clone();
                let hover_sent_row = self.hover_sent.clone();
                let hover_sent_move = self.hover_sent.clone();
                let session = model.session;
                let target = HoverTarget::Row(i);
                row_el = row_el
                    .cursor_pointer()
                    .hover(|s| s.bg(if active { primary_bg_hover } else { hover_bg }))
                    .on_hover(move |hovered, window, _| {
                        let key = (session, target);
                        if *hovered {
                            if window.is_window_hovered() && hover_sent_row.get() != Some(key) {
                                hover_sent_row.set(Some(key));
                                let _ = tx_hover.send(Msg::PickHoverEnter(session, target));
                            }
                        } else if hover_sent_row.get() == Some(key) {
                            hover_sent_row.set(None);
                            let _ = tx_hover.send(Msg::PickHoverLeave(session, target));
                        }
                    })
                    .on_mouse_move(move |_, _, _| {
                        let key = (session, target);
                        if hover_sent_move.get() != Some(key) {
                            hover_sent_move.set(Some(key));
                            let _ = tx_move.send(Msg::PickHoverEnter(session, target));
                        }
                    })
                    .on_click(move |_, _, _| {
                        let _ = tx_row.send(Msg::PickChoose(i));
                    });
            }

            list = list.child(row_el);
        }
        list
    }
}

pub(super) fn format_rel_time(ts: u64) -> String {
    let diff = now_ms().saturating_sub(ts) / 1000;
    if diff < 60 {
        "刚刚".into()
    } else if diff < 3600 {
        format!("{} 分钟前", diff / 60)
    } else {
        format!("{} 小时前", diff / 3600)
    }
}

impl Render for PickView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let hub = self.hub.read(cx);
        if !hub.pick.visible {
            return div().size_full();
        }

        let theme = cx.theme();
        window.set_rem_size(theme.font_size);
        let font_family = theme.font_family.clone();

        let ui = cx.qoder();
        let model = &hub.pick;
        let dock_edge = hub.snapshot_settings.pick_dock_edge;
        let fold_icon = match dock_edge {
            PickDockEdge::Top => "chevron-up",
            PickDockEdge::Bottom => "chevron-down",
        };
        let expand_icon = match dock_edge {
            PickDockEdge::Top => "chevron-down",
            PickDockEdge::Bottom => "chevron-up",
        };
        let level = hub.level;
        let levels = if model.recording {
            hub.level_history.snapshot()
        } else {
            Vec::new()
        };
        let now = Instant::now();
        let scroll = if model.recording {
            hub.level_history.scroll_fraction(now)
        } else {
            0.0
        };
        let elapsed = hub.anim_start.elapsed().as_secs_f32();
        let tx = hub.tx.clone();

        let reduce = cx.reduce_motion();
        let appear_t = motion::progress(self.appear_start, 160.0, reduce);
        let view_t = motion::progress(self.view_anim_start, motion::DURATION_FAST_MS, reduce);
        let appear_ease = motion::ease_emphasized(appear_t);
        let view_ease = motion::ease_emphasized(view_t);
        let card_ease = appear_ease.min(view_ease);
        let appear_opacity = 0.28 + 0.72 * card_ease;
        let appear_offset = (1.0 - card_ease) * 6.0;
        let stagger_active = motion::progress(self.view_anim_start, 270.0, reduce) < 1.0;
        let sel_t = motion::progress(self.sel_anim_start, motion::DURATION_FAST_MS, reduce);
        let sel_ease = motion::ease_out(sel_t);
        let fin_t = motion::progress(self.fin_reveal_start, motion::DURATION_BASE_MS, reduce);
        let fin_ease = motion::ease_emphasized(fin_t);

        let waiting = model
            .rows
            .iter()
            .filter(|r| matches!(r.state, RowState::Listen | RowState::Wait))
            .count();
        let in_history = model.history.is_some();
        let any_busy = !in_history
            && (model.recording
                || model.locked_pending
                || waiting > 0
                || model.jev == JevStatus::Busy
                || model
                    .finalized
                    .as_ref()
                    .is_some_and(|f| matches!(f.state, FinalizedState::Busy | FinalizedState::Idle)));
        if (any_busy
            || appear_t < 1.0
            || view_t < 1.0
            || stagger_active
            || sel_t < 1.0
            || fin_t < 1.0)
            && !reduce
        {
            window.request_animation_frame();
        }

        let rc = RenderContext {
            ui,
            font_family,
            dock_edge,
            fold_icon,
            expand_icon,
            level,
            levels,
            scroll,
            elapsed,
            reduce,
            appear_opacity,
            appear_offset,
            sel_ease,
            fin_ease,
            tx: tx.clone(),
        };
        let _ = rc.dock_edge;

        if !model.expanded {
            return self.render_chip(model, &rc, cx);
        }
        if let Some(hist) = &model.history {
            return self.render_history(hist, &rc);
        }

        let surface = ui.surface();
        let elevated = ui.role("bg-elevated");
        let border = ui.border();
        let fg = ui.text();
        let fg_muted = ui.subtle();
        let fg_dim = ui.role("text-tertiary");
        let primary = ui.primary();
        let primary_bg = ui.role("primary-bg");
        let hover_bg = ui.role("sidebar-hover");
        let fill_tertiary = ui.role("fill-tertiary");
        let ok_color = ui.role("success");
        let ok_bg = ui.role("success-bg");
        let err_color = ui.role("error");
        let err_bg = ui.role("error-bg");

        let done_count = model
            .rows
            .iter()
            .filter(|r| r.state == RowState::Final)
            .count();

        let mut card = div()
            .flex()
            .flex_col()
            .w_full()
            .max_h_full()
            .rounded(ui.s(16.0))
            .bg(surface)
            .border_1()
            .border_color(border)
            .shadow(overlay_shadows(ui))
            .text_color(fg)
            .overflow_hidden();

        // === 顶部 Qoder 状态栏（固定不压缩） ===
        let tx_close = tx.clone();
        let tx_fold_hdr = tx.clone();
        let mut hd = div()
            .flex()
            .items_center()
            .flex_shrink_0()
            .gap(ui.s(10.0))
            .min_h(ui.ctrl_h(44.0, 13.0))
            .px(ui.s(14.0))
            .rounded_tl(ui.s(15.0))
            .rounded_tr(ui.s(15.0))
            .bg(elevated)
            .border_b_1()
            .border_color(border);

        if model.recording {
            let hold_hint = if model.hover_release {
                let key = if model.hold_key_name.is_empty() {
                    "录音键".to_string()
                } else {
                    model.hold_key_name.clone()
                };
                if model.hovered.is_some() {
                    format!("已瞄准 · 松开 {key} 即上屏")
                } else {
                    format!("移至目标项 · 松开 {key} 即上屏")
                }
            } else {
                "聆听中 · 松开结束".to_string()
            };
            hd = hd
                .child(qoder_mic_badge(
                    ui,
                    f32::from(ui.s(24.0)),
                    f32::from(ui.s(13.0)),
                    true,
                    rc.level,
                    rc.elapsed,
                    rc.reduce,
                ))
                .child(qoder_live_waveform(
                    ui,
                    rc.levels.clone(),
                    true,
                    rc.scroll,
                    rc.elapsed,
                    f32::from(ui.s(128.0)),
                    f32::from(ui.s(24.0)),
                ))
                .child(
                    div()
                        .text_size(ui.fs(12.0))
                        .font_weight(if model.hover_release && model.hovered.is_some() {
                            FontWeight::MEDIUM
                        } else {
                            FontWeight::NORMAL
                        })
                        .text_color(if model.hover_release && model.hovered.is_some() {
                            primary
                        } else {
                            fg_muted
                        })
                        .child(hold_hint),
                );
        } else if model.locked_pending {
            hd = hd
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(ui.s(6.0))
                        .min_h(ui.ctrl_h(24.0, 11.5))
                        .px(ui.s(9.0))
                        .rounded_full()
                        .bg(primary_bg)
                        .text_size(ui.fs(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(primary)
                        .child(qoder_thinking_matrix(
                            primary,
                            rc.elapsed,
                            f32::from(ui.s(12.0)),
                            rc.reduce,
                        ))
                        .child(qoder_shimmer_text("pick-hd-lock", "已锁定悬停项", ui, cx)),
                )
                .child(
                    div()
                        .text_size(ui.fs(12.0))
                        .text_color(fg_muted)
                        .child("定稿后自动上屏"),
                );
        } else {
            let status_pill = if let Some(fin) = &model.finalized {
                match fin.state {
                    FinalizedState::Busy => div()
                        .flex()
                        .items_center()
                        .gap(ui.s(6.0))
                        .min_h(ui.ctrl_h(24.0, 11.5))
                        .px(ui.s(9.0))
                        .rounded_full()
                        .bg(primary_bg)
                        .text_size(ui.fs(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(primary)
                        .child(qoder_thinking_matrix(
                            primary,
                            rc.elapsed,
                            f32::from(ui.s(12.0)),
                            rc.reduce,
                        ))
                        .child(qoder_shimmer_text("pick-hd-llm", "LLM 融合定稿中", ui, cx)),
                    FinalizedState::Ready => div()
                        .flex()
                        .items_center()
                        .gap(ui.s(5.0))
                        .min_h(ui.ctrl_h(24.0, 11.5))
                        .px(ui.s(9.0))
                        .rounded_full()
                        .bg(ok_bg)
                        .text_size(ui.fs(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(ok_color)
                        .child(icon("sparkles-filled").size(ui.s(12.5)))
                        .child("LLM 定稿完成"),
                    FinalizedState::Skipped => div()
                        .flex()
                        .items_center()
                        .gap(ui.s(5.0))
                        .min_h(ui.ctrl_h(24.0, 11.5))
                        .px(ui.s(9.0))
                        .rounded_full()
                        .bg(ok_bg)
                        .text_size(ui.fs(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(ok_color)
                        .child(icon("circle-check-filled").size(ui.s(13.0)))
                        .child("候选一致 · 已省去 LLM"),
                    FinalizedState::Failed => div()
                        .flex()
                        .items_center()
                        .gap(ui.s(5.0))
                        .min_h(ui.ctrl_h(24.0, 11.5))
                        .px(ui.s(9.0))
                        .rounded_full()
                        .bg(err_bg)
                        .text_size(ui.fs(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(err_color)
                        .child(icon("alert-circle-filled").size(ui.s(13.0)))
                        .child("定稿失败，请手选"),
                    FinalizedState::Idle => div()
                        .flex()
                        .items_center()
                        .gap(ui.s(6.0))
                        .min_h(ui.ctrl_h(24.0, 11.5))
                        .px(ui.s(9.0))
                        .rounded_full()
                        .bg(fill_tertiary)
                        .text_size(ui.fs(11.5))
                        .text_color(fg_muted)
                        .child(qoder_thinking_matrix(
                            primary,
                            rc.elapsed,
                            f32::from(ui.s(12.0)),
                            rc.reduce,
                        ))
                        .child(qoder_shimmer_text(
                            "pick-hd-idle",
                            format!("定稿中 {done_count}/{}", model.rows.len()),
                            ui,
                            cx,
                        )),
                }
            } else if model.jev == JevStatus::Busy {
                div()
                    .flex()
                    .items_center()
                    .gap(ui.s(6.0))
                    .min_h(ui.ctrl_h(24.0, 11.5))
                    .px(ui.s(9.0))
                    .rounded_full()
                    .bg(primary_bg)
                    .text_size(ui.fs(11.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(primary)
                    .child(qoder_thinking_matrix(
                        primary,
                        rc.elapsed,
                        f32::from(ui.s(12.0)),
                        rc.reduce,
                    ))
                    .child(qoder_shimmer_text("pick-hd-jev", "智能优选中", ui, cx))
            } else if model.jev == JevStatus::LowConfidence {
                div()
                    .flex()
                    .items_center()
                    .gap(ui.s(5.0))
                    .min_h(ui.ctrl_h(24.0, 11.5))
                    .px(ui.s(9.0))
                    .rounded_full()
                    .bg(ui.role("warning-bg"))
                    .text_size(ui.fs(11.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(ui.role("warning"))
                    .child(icon("sparkles").size(ui.s(13.0)))
                    .child("分歧较大，已标推荐")
            } else if model.jev == JevStatus::Failed {
                div()
                    .flex()
                    .items_center()
                    .gap(ui.s(5.0))
                    .min_h(ui.ctrl_h(24.0, 11.5))
                    .px(ui.s(9.0))
                    .rounded_full()
                    .bg(err_bg)
                    .text_size(ui.fs(11.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(err_color)
                    .child(icon("alert-circle-filled").size(ui.s(13.0)))
                    .child("优选失败，请手选")
            } else if waiting > 0 {
                div()
                    .flex()
                    .items_center()
                    .gap(ui.s(6.0))
                    .min_h(ui.ctrl_h(24.0, 11.5))
                    .px(ui.s(9.0))
                    .rounded_full()
                    .bg(fill_tertiary)
                    .text_size(ui.fs(11.5))
                    .text_color(fg_muted)
                    .child(qoder_thinking_matrix(
                        primary,
                        rc.elapsed,
                        f32::from(ui.s(12.0)),
                        rc.reduce,
                    ))
                    .child(qoder_shimmer_text(
                        "pick-hd-wait",
                        format!("识别中 {done_count}/{}", model.rows.len()),
                        ui,
                        cx,
                    ))
            } else {
                div()
                    .flex()
                    .items_center()
                    .gap(ui.s(5.0))
                    .min_h(ui.ctrl_h(24.0, 11.5))
                    .px(ui.s(9.0))
                    .rounded_full()
                    .bg(ok_bg)
                    .text_size(ui.fs(11.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(ok_color)
                    .child(icon("circle-check-filled").size(ui.s(13.0)))
                    .child("全部完成")
            };

            let summary = if done_count > 0 && !model.rows.is_empty() {
                format!("{done_count}/{} 路可用 · 按回车上屏", model.rows.len())
            } else {
                String::new()
            };

            hd = hd.child(status_pill).when(!summary.is_empty(), |d| {
                d.child(div().text_size(ui.fs(12.0)).text_color(fg_muted).child(summary))
            });
        }

        hd = hd
            .child(
                div()
                    .id("pick-fold-top")
                    .ml_auto()
                    .w(ui.s(26.0))
                    .h(ui.s(26.0))
                    .rounded(ui.s(7.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .text_color(fg_muted)
                    .hover(|s| s.bg(hover_bg).text_color(fg))
                    .tooltip(|w, cx| Tooltip::new("收起为胶囊").build(w, cx))
                    .on_click(move |_, _, _| {
                        let _ = tx_fold_hdr.send(Msg::PickExpand(false));
                    })
                    .child(icon(rc.fold_icon).size(ui.s(14.0))),
            )
            .child(
                div()
                    .id("pick-close")
                    .w(ui.s(26.0))
                    .h(ui.s(26.0))
                    .rounded(ui.s(7.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .text_color(fg_muted)
                    .hover(|s| s.bg(hover_bg).text_color(fg))
                    .tooltip(|w, cx| Tooltip::new("取消并关闭 (Esc)").build(w, cx))
                    .on_click(move |_, _, _| {
                        let _ = tx_close.send(Msg::PickKey(Special::Escape));
                    })
                    .child(icon("x").size(ui.s(14.0))),
            );
        card = card.child(hd);

        // === 可滚动中间主体（含顶部 LLM 最终定稿卡 + 全部候选渠道行），保证底栏永不裁切 ===
        let mut body_scroll = div()
            .id("pick-list-scroll")
            .w_full()
            .min_w_0()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .flex()
            .flex_col();

        if let Some(fin) = &model.finalized {
            body_scroll = body_scroll.child(self.render_finalized(model, fin, &rc, cx));
        }
        body_scroll = body_scroll.child(self.render_candidates(model, &rc, cx));
        card = card.child(body_scroll);

        // === 底部 Qoder 快捷键提示栏（固定不压缩，永不裁切） ===
        let tx_tab = tx.clone();
        let mut ft = div()
            .flex()
            .items_center()
            .flex_shrink_0()
            .gap(ui.s(10.0))
            .min_h(ui.ctrl_h(38.0, 11.0))
            .px(ui.s(12.0))
            .rounded_bl(ui.s(15.0))
            .rounded_br(ui.s(15.0))
            .bg(elevated)
            .border_t_1()
            .border_color(border)
            .text_size(ui.fs(11.0))
            .text_color(fg_muted);

        if model.hover_release && model.recording {
            let hold_lbl = if model.hold_key_name.is_empty() {
                "录音键".to_string()
            } else {
                model.hold_key_name.clone()
            };
            ft = ft
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(ui.s(4.0))
                        .child(qoder_kbd(ui, "鼠标悬停"))
                        .child("瞄准候选"),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(ui.s(4.0))
                        .child(qoder_kbd(ui, format!("松开 {hold_lbl}")))
                        .child("立即上屏"),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(ui.s(4.0))
                        .child(qoder_kbd(ui, "Esc"))
                        .child("取消"),
                );
        } else {
            let max_key = model.rows.len().clamp(1, 9);
            ft = ft
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(ui.s(4.0))
                        .child(qoder_kbd(ui, format!("1-{max_key}")))
                        .child("选择"),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(ui.s(4.0))
                        .child(qoder_kbd(ui, "↑↓"))
                        .child("切换"),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(ui.s(4.0))
                        .child(qoder_kbd(ui, "↵"))
                        .child("上屏"),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(ui.s(4.0))
                        .child(qoder_kbd(ui, "Esc"))
                        .child("取消"),
                )
                .child(
                    div()
                        .id("pick-tab-hist")
                        .flex()
                        .items_center()
                        .gap(ui.s(4.0))
                        .px(ui.s(6.0))
                        .py(ui.s(3.0))
                        .rounded(ui.s(6.0))
                        .cursor_pointer()
                        .hover(|s| s.bg(hover_bg).text_color(fg))
                        .on_click(move |_, _, _| {
                            let _ = tx_tab.send(Msg::PickKey(Special::Tab));
                        })
                        .child(qoder_kbd(ui, "Tab"))
                        .child("历史"),
                );

            if model.recording {
                ft = ft.child(
                    div()
                        .ml_auto()
                        .text_size(ui.fs(11.0))
                        .text_color(fg_dim)
                        .child("可提前预选"),
                );
            }
        }

        card = card.child(ft);
        div()
            .size_full()
            .font_family(rc.font_family)
            .p(px(SHADOW_PAD))
            .pt(px(SHADOW_PAD + rc.appear_offset))
            .opacity(rc.appear_opacity)
            .child(card)
    }
}
