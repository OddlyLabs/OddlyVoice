//! Qoder Design System 动效基础设施与微件（全 GPU 原生 SDF quad 渲染，零每帧 CPU Path 细分）：
//! - 严格对齐 `qoder-design-kit` 动效时序（120 / 150 / 200 / 220 / 320ms）与贝塞尔曲线
//!   (`ease_out`, `ease_emphasized`, `ease_standard`)
//! - `qoder_thinking_matrix`: Qoder 标志性 3×3 对角波纹思考点阵（`.q-thinking`，1.4s 节奏）
//! - `qoder_loader_bars`: Qoder 5 柱声律加载器（`.q-loader--bars`，1.15s 节奏）
//! - `qoder_loader_comet`: Qoder 轨道彗星加载环（`.q-loader--comet`，1.0s 节奏）
//! - `qoder_ambient_dots`: Qoder 极轻背景点阵纹理（`q-dot-field`，24px 网格 + 径向柔隐）
//! - `qoder_shimmer_text`: Qoder 静谧扫光文字（2.15s 柔和掠光，自动尊重 `reduce_motion`）
//! - `qoder_mic_badge`: 录音态同心植物脉动环（克制低饱和 `primary` 扩散，无霓虹光晕）
//! - `qoder_pulse_dot`: 呼吸状态点（监听/运行中温和脉动）
use gpui_kit::component::shimmer::ShimmerText;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, BorderStyle, Bounds, Corners, Div, Edges, ElementId, Hsla, IntoElement,
    ParentElement as _, Pixels, SharedString, Styled as _, Window, canvas, div, hsla, point, px,
    quad, size, transparent_black,
};
use qoder_design_gpui::{QTheme, icon, metrics};
use std::time::{Duration, Instant};

// ===== Qoder 官方时序常量（直接对齐 qoder_design_kit::metrics） =====

#[allow(dead_code)]
pub const DURATION_MICRO_MS: f32 = metrics::DURATION_MICRO as f32; // 120ms
pub const DURATION_FAST_MS: f32 = metrics::DURATION_FAST as f32; // 150ms
pub const DURATION_BASE_MS: f32 = metrics::DURATION_BASE as f32; // 200ms
pub const DURATION_LAYOUT_MS: f32 = metrics::DURATION_LAYOUT as f32; // 220ms
#[allow(dead_code)]
pub const DURATION_DRAWER_MS: f32 = metrics::DURATION_DRAWER as f32; // 320ms
pub const DURATION_THEME_FADE_MS: f32 = 160.0; // View Transition 主题交叉淡化

/// 精确求解 CSS `cubic-bezier(x1, y1, x2, y2)` 在归一化时间 `t ∈ [0, 1]` 处的输出值。
/// 使用 6 步 Newton-Raphson + 二分兜底，确保单调收敛且零分配。
pub fn cubic_bezier(x1: f32, y1: f32, x2: f32, y2: f32, t: f32) -> f32 {
    let x = t.clamp(0.0, 1.0);
    if x <= 0.0 {
        return 0.0;
    }
    if x >= 1.0 {
        return 1.0;
    }
    let sample_x = |u: f32| -> f32 {
        let inv = 1.0 - u;
        3.0 * inv * inv * u * x1 + 3.0 * inv * u * u * x2 + u * u * u
    };
    let sample_dx = |u: f32| -> f32 {
        let inv = 1.0 - u;
        3.0 * inv * inv * x1 + 6.0 * inv * u * (x2 - x1) + 3.0 * u * u * (1.0 - x2)
    };
    let sample_y = |u: f32| -> f32 {
        let inv = 1.0 - u;
        3.0 * inv * inv * u * y1 + 3.0 * inv * u * u * y2 + u * u * u
    };

    let mut u = x;
    let mut lo = 0.0_f32;
    let mut hi = 1.0_f32;
    for _ in 0..6 {
        let err = sample_x(u) - x;
        if err.abs() < 1e-5 {
            break;
        }
        if err > 0.0 {
            hi = u;
        } else {
            lo = u;
        }
        let dx = sample_dx(u);
        if dx.abs() > 1e-5 {
            let next = u - err / dx;
            if next > lo && next < hi {
                u = next;
                continue;
            }
        }
        u = 0.5 * (lo + hi);
    }
    sample_y(u)
}

/// Qoder `--q-ease-out`: `cubic-bezier(0.2, 0.8, 0.2, 1)` — 轻快收尾，用于微交互与布局展开
#[inline]
pub fn ease_out(t: f32) -> f32 {
    cubic_bezier(0.2, 0.8, 0.2, 1.0, t)
}

/// Qoder `--q-ease-emphasized`: `cubic-bezier(0.16, 1, 0.3, 1)` — 浮层、页面、抽屉入场，瞬启零回弹
#[inline]
pub fn ease_emphasized(t: f32) -> f32 {
    cubic_bezier(0.16, 1.0, 0.3, 1.0, t)
}

/// Qoder `--q-ease-standard`: `cubic-bezier(0.4, 0, 0.2, 1)` — 对称标准过渡，用于开关与分体/合并形变
#[inline]
pub fn ease_standard(t: f32) -> f32 {
    cubic_bezier(0.4, 0.0, 0.2, 1.0, t)
}

/// 归一化计时器进度（0.0..=1.0），自动尊重 `reduce_motion`
#[inline]
pub fn progress(start: Instant, duration_ms: f32, reduce_motion: bool) -> f32 {
    if reduce_motion || duration_ms <= 0.0 {
        return 1.0;
    }
    (start.elapsed().as_secs_f32() * 1000.0 / duration_ms).clamp(0.0, 1.0)
}

/// 带延迟的错峰入场进度（用于候选行/抽屉条目微妙级联）
#[inline]
pub fn stagger_progress(
    start: Instant,
    delay_ms: f32,
    duration_ms: f32,
    reduce_motion: bool,
) -> f32 {
    if reduce_motion || duration_ms <= 0.0 {
        return 1.0;
    }
    let elapsed_ms = start.elapsed().as_secs_f32() * 1000.0;
    ((elapsed_ms - delay_ms) / duration_ms).clamp(0.0, 1.0)
}

#[inline]
pub fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

/// 平滑插值两个 HSLA 颜色（自动处理色相最短弧）
pub fn lerp_hsla(a: Hsla, b: Hsla, t: f32) -> Hsla {
    let t = t.clamp(0.0, 1.0);
    let mut dh = b.h - a.h;
    if dh > 0.5 {
        dh -= 1.0;
    } else if dh < -0.5 {
        dh += 1.0;
    }
    let h = (a.h + dh * t).rem_euclid(1.0);
    hsla(
        h,
        lerp(a.s, b.s, t),
        lerp(a.l, b.l, t),
        lerp(a.a, b.a, t),
    )
}

/// 轻量标量过渡动画器（合并 from/to/start 字段，降低视图样板代码）
#[derive(Clone, Copy, Debug)]
pub struct Transition {
    pub from: f32,
    pub to: f32,
    pub start: Instant,
    pub duration_ms: f32,
}

impl Transition {
    pub fn settled(val: f32, duration_ms: f32) -> Self {
        Self {
            from: val,
            to: val,
            start: Instant::now() - Duration::from_secs(2),
            duration_ms,
        }
    }

    pub fn animate_to(&mut self, next: f32, ease_fn: fn(f32) -> f32, reduce_motion: bool) {
        if (next - self.to).abs() <= 1e-4 {
            return;
        }
        self.from = self.value(ease_fn, reduce_motion);
        self.to = next;
        self.start = Instant::now();
    }

    pub fn snap(&mut self, val: f32) {
        self.from = val;
        self.to = val;
        self.start = Instant::now() - Duration::from_secs(2);
    }

    #[inline]
    pub fn value(&self, ease_fn: fn(f32) -> f32, reduce_motion: bool) -> f32 {
        if reduce_motion {
            return self.to;
        }
        let t = ease_fn(progress(self.start, self.duration_ms, false));
        lerp(self.from, self.to, t)
    }

    #[inline]
    pub fn is_active(&self, reduce_motion: bool) -> bool {
        progress(self.start, self.duration_ms, reduce_motion) < 1.0
    }
}

/// GPU 原生抗锯齿实心圆（SDF quad，零 CPU Path 细分）
#[inline]
pub fn paint_circle(window: &mut Window, cx: Pixels, cy: Pixels, r: Pixels, color: Hsla) {
    if r <= px(0.1) || color.a <= 0.001 {
        return;
    }
    let b = Bounds::new(point(cx - r, cy - r), size(r * 2.0, r * 2.0));
    window.paint_quad(quad(
        b,
        Corners::all(r),
        color,
        Edges::all(px(0.0)),
        transparent_black(),
        BorderStyle::Solid,
    ));
}

/// GPU 原生抗锯齿胶囊（SDF quad，零 CPU Path 细分）
#[inline]
pub fn paint_capsule(window: &mut Window, rect: Bounds<Pixels>, color: Hsla) {
    let radius = rect.size.width.min(rect.size.height) * 0.5;
    if radius <= px(0.1) || color.a <= 0.001 {
        return;
    }
    window.paint_quad(quad(
        rect,
        Corners::all(radius),
        color,
        Edges::all(px(0.0)),
        transparent_black(),
        BorderStyle::Solid,
    ));
}

/// GPU 原生抗锯齿空心圆环（SDF quad 边框，零 CPU Path 细分）
#[inline]
pub fn paint_ring(
    window: &mut Window,
    cx: Pixels,
    cy: Pixels,
    outer_r: Pixels,
    stroke_w: Pixels,
    color: Hsla,
) {
    if outer_r <= px(0.5) || stroke_w <= px(0.1) || color.a <= 0.001 {
        return;
    }
    let b = Bounds::new(
        point(cx - outer_r, cy - outer_r),
        size(outer_r * 2.0, outer_r * 2.0),
    );
    window.paint_quad(quad(
        b,
        Corners::all(outer_r),
        transparent_black(),
        Edges::all(stroke_w),
        color,
        BorderStyle::Solid,
    ));
}

/// Qoder 标志性 3×3 思考点阵（`.q-thinking` / `qoder-thinking-dot-matrix`）：
/// - 1.4s 对角波纹周期，按 `(row + col)` 对角线错峰 `-0.15s`
/// - `reduce_motion` 下呈现静谧 56% 不透明度静止点阵
pub fn qoder_thinking_matrix(
    color: Hsla,
    elapsed_secs: f32,
    box_size: f32,
    reduce_motion: bool,
) -> Div {
    div()
        .w(px(box_size))
        .h(px(box_size))
        .flex_shrink_0()
        .child(
            canvas(
                |_, _, _| {},
                move |bounds: Bounds<Pixels>, _, window, _| {
                    let side = f32::from(bounds.size.width.min(bounds.size.height));
                    let dot_max = (side * 0.22).clamp(1.8, 4.0);
                    let inset = dot_max * 0.55;
                    let span = (side - inset * 2.0).max(1.0);
                    let step = span / 2.0;
                    let ox = f32::from(bounds.origin.x)
                        + (f32::from(bounds.size.width) - side) * 0.5
                        + inset;
                    let oy = f32::from(bounds.origin.y)
                        + (f32::from(bounds.size.height) - side) * 0.5
                        + inset;
                    const PERIOD: f32 = 1.4;

                    for row in 0..3 {
                        for col in 0..3 {
                            let diag = (row + col) as f32;
                            let (alpha, scale) = if reduce_motion {
                                (0.56_f32, 0.88_f32)
                            } else {
                                let phase =
                                    ((elapsed_secs + diag * 0.15) / PERIOD).rem_euclid(1.0);
                                if phase < 0.36 {
                                    let p = ease_standard(phase / 0.36);
                                    (lerp(0.24, 1.0, p), lerp(0.72, 1.0, p))
                                } else if phase < 0.68 {
                                    let p = ease_standard((phase - 0.36) / 0.32);
                                    (lerp(1.0, 0.44, p), lerp(1.0, 0.82, p))
                                } else {
                                    let p = ease_standard((phase - 0.68) / 0.32);
                                    (lerp(0.44, 0.24, p), lerp(0.82, 0.72, p))
                                }
                            };
                            let cx = px(ox + col as f32 * step);
                            let cy = px(oy + row as f32 * step);
                            let r = px(dot_max * 0.5 * scale);
                            let c = hsla(color.h, color.s, color.l, color.a * alpha);
                            paint_circle(window, cx, cy, r, c);
                        }
                    }
                },
            )
            .size_full(),
        )
}

/// Qoder 静谧扫光文字（2.15s 节奏，自动适配当前主题并在 `reduce_motion` 下静止）
pub fn qoder_shimmer_text(
    id: impl Into<ElementId>,
    text: impl Into<SharedString>,
    ui: QTheme,
    cx: &App,
) -> impl IntoElement {
    let text = text.into();
    let highlight = if ui.is_dark() {
        ui.text()
    } else {
        ui.primary()
    };
    if cx.reduce_motion() {
        div().child(text).into_any_element()
    } else {
        ShimmerText::new(text)
            .id(id)
            .duration(Duration::from_millis(2150))
            .spread(0.32)
            .highlight_color(highlight)
            .into_any_element()
    }
}

/// Qoder 录音态麦克风徽标：在录音激活时向外扩散一层极轻的植物主色同心呼吸环（无霓虹光晕）
pub fn qoder_mic_badge(
    ui: QTheme,
    size_px: f32,
    icon_px: f32,
    active: bool,
    level: f32,
    elapsed_secs: f32,
    reduce_motion: bool,
) -> Div {
    let primary = ui.primary();
    let bg = ui.role("primary-bg");
    let intensity = (0.45 + level.clamp(0.0, 1.0) * 0.55).clamp(0.45, 1.0);
    div()
        .relative()
        .w(px(size_px))
        .h(px(size_px))
        .rounded_full()
        .flex_shrink_0()
        .bg(bg)
        .flex()
        .items_center()
        .justify_center()
        .text_color(primary)
        .when(active && !reduce_motion, |d| {
            d.child(
                canvas(
                    |_, _, _| {},
                    move |bounds: Bounds<Pixels>, _, window, _| {
                        let center = bounds.center();
                        let base_r = bounds.size.width.min(bounds.size.height) * 0.5;
                        for wave in 0..2 {
                            let phase =
                                ((elapsed_secs / 1.7) + wave as f32 * 0.5).rem_euclid(1.0);
                            let eased = ease_out(phase);
                            let r = base_r * (0.88 + 0.50 * eased);
                            let alpha = (1.0 - phase).powf(1.6) * 0.34 * intensity;
                            if alpha > 0.015 {
                                let col = hsla(primary.h, primary.s, primary.l, alpha);
                                paint_ring(window, center.x, center.y, r, px(1.35), col);
                            }
                        }
                    },
                )
                .absolute()
                .inset_0(),
            )
        })
        .child(icon("microphone").size(px(icon_px)))
}

/// 温和呼吸状态点（监听启用/录音中呼吸，暂停或 reduce_motion 时保持稳定）
pub fn qoder_pulse_dot(
    color: Hsla,
    size_px: f32,
    pulsing: bool,
    elapsed_secs: f32,
    reduce_motion: bool,
) -> Div {
    let (ring_alpha, ring_scale) = if pulsing && !reduce_motion {
        let phase = (elapsed_secs / 2.2).rem_euclid(1.0);
        let eased = ease_out(phase);
        ((1.0 - phase).powf(1.5) * 0.36, 1.0 + 1.15 * eased)
    } else {
        (0.0, 1.0)
    };
    div()
        .relative()
        .w(px(size_px))
        .h(px(size_px))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .when(ring_alpha > 0.01, |d| {
            d.child(
                canvas(
                    |_, _, _| {},
                    move |bounds: Bounds<Pixels>, _, window, _| {
                        let c = bounds.center();
                        let r = bounds.size.width * 0.5 * ring_scale;
                        let col = hsla(color.h, color.s, color.l, ring_alpha);
                        paint_circle(window, c.x, c.y, r, col);
                    },
                )
                .absolute()
                .inset_0(),
            )
        })
        .child(div().w(px(size_px)).h(px(size_px)).rounded_full().bg(color))
}

/// Qoder 5 柱声律加载器（对齐 `.q-loader--bars`：1.15s 周期、错峰 0.12s、35%→100% 纵伸）
pub fn qoder_loader_bars(
    color: Hsla,
    elapsed_secs: f32,
    width_px: f32,
    height_px: f32,
    reduce_motion: bool,
) -> Div {
    const DELAYS: [f32; 5] = [0.0, 0.12, 0.24, 0.36, 0.48];
    const PERIOD: f32 = 1.15;
    div()
        .w(px(width_px))
        .h(px(height_px))
        .flex_shrink_0()
        .child(
            canvas(
                |_, _, _| {},
                move |bounds: Bounds<Pixels>, _, window, _| {
                    let w = f32::from(bounds.size.width);
                    let h = f32::from(bounds.size.height);
                    let bar_w = (w * 0.12).clamp(1.8, 3.0);
                    let gap = (w - bar_w * 5.0).max(4.0) / 4.0;
                    let total = bar_w * 5.0 + gap * 4.0;
                    let left0 = f32::from(bounds.origin.x) + (w - total) * 0.5;
                    let mid_y = f32::from(bounds.origin.y) + h * 0.5;
                    let max_h = (h * 0.86).max(bar_w);
                    for (ix, delay) in DELAYS.iter().enumerate() {
                        let (scale_y, alpha) = if reduce_motion {
                            (0.55 + (ix % 2) as f32 * 0.2, 0.72)
                        } else {
                            let phase = ((elapsed_secs - delay) / PERIOD).rem_euclid(1.0);
                            let wave = 0.5 - 0.5 * (phase * std::f32::consts::TAU).cos();
                            (lerp(0.35, 1.0, wave), lerp(0.38, 1.0, wave))
                        };
                        let bh = (max_h * scale_y).max(bar_w);
                        let rect = Bounds::new(
                            point(
                                px(left0 + (bar_w + gap) * ix as f32),
                                px(mid_y - bh * 0.5),
                            ),
                            size(px(bar_w), px(bh)),
                        );
                        let col = hsla(color.h, color.s, color.l, color.a * alpha);
                        paint_capsule(window, rect, col);
                    }
                },
            )
            .size_full(),
        )
}

/// Qoder 轨道彗星加载环（对齐 `.q-loader--comet`：静谧浅轨 + 旋转主色光点与尾迹）
pub fn qoder_loader_comet(
    color: Hsla,
    elapsed_secs: f32,
    size_px: f32,
    reduce_motion: bool,
) -> Div {
    div()
        .w(px(size_px))
        .h(px(size_px))
        .flex_shrink_0()
        .child(
            canvas(
                |_, _, _| {},
                move |bounds: Bounds<Pixels>, _, window, _| {
                    let center = bounds.center();
                    let side = f32::from(bounds.size.width.min(bounds.size.height));
                    let r = (side * 0.39).max(2.0);
                    let stroke = (side * 0.08).clamp(1.0, 1.8);
                    let track_col = hsla(color.h, color.s, color.l, color.a * 0.22);
                    paint_ring(
                        window,
                        center.x,
                        center.y,
                        px(r + stroke * 0.5),
                        px(stroke),
                        track_col,
                    );
                    let base_angle = if reduce_motion {
                        -std::f32::consts::FRAC_PI_2
                    } else {
                        elapsed_secs * std::f32::consts::TAU * 0.92 - std::f32::consts::FRAC_PI_2
                    };
                    let dot_r = (side * 0.12).clamp(1.2, 2.4);
                    for tail in (0..4).rev() {
                        let a = base_angle - tail as f32 * 0.34;
                        let frac = 1.0 - tail as f32 * 0.24;
                        let dx = a.cos() * r;
                        let dy = a.sin() * r;
                        let c = hsla(color.h, color.s, color.l, color.a * frac.powf(1.5));
                        paint_circle(
                            window,
                            center.x + px(dx),
                            center.y + px(dy),
                            px(dot_r * frac),
                            c,
                        );
                    }
                },
            )
            .size_full(),
        )
}

/// Qoder 极轻背景点阵纹理（对齐 `DotTextureStyle::Radial` / `q-dot-field` 24px 网格），
/// 录音激活时随实时音量呈现极克制的径向微明，静息时几乎无感，保持 Qoder 安静建筑感。
pub fn qoder_ambient_dots(
    ui: QTheme,
    active: bool,
    level: f32,
    elapsed_secs: f32,
    reduce_motion: bool,
) -> Div {
    let dot_col = if active {
        ui.primary()
    } else {
        ui.role("text-tertiary")
    };
    let is_dark = ui.is_dark();
    let voice = level.clamp(0.0, 1.0);
    div()
        .absolute()
        .inset_0()
        .overflow_hidden()
        .child(
            canvas(
                |_, _, _| {},
                move |bounds: Bounds<Pixels>, _, window, _| {
                    let w = f32::from(bounds.size.width);
                    let h = f32::from(bounds.size.height);
                    if w < 80.0 || h < 80.0 {
                        return;
                    }
                    let step = 24.0_f32;
                    let cx = f32::from(bounds.origin.x) + w * 0.5;
                    let cy = f32::from(bounds.origin.y) + (h * 0.34).min(210.0);
                    let max_r = (w * 0.42).clamp(180.0, 380.0);
                    let max_r_sq = max_r * max_r;
                    let cols = (w / step).ceil() as i32;
                    let rows = (h / step).ceil() as i32;
                    let base_alpha = if active {
                        if is_dark { 0.17 } else { 0.14 }
                    } else if is_dark {
                        0.09
                    } else {
                        0.075
                    };
                    let wave_front = if active && !reduce_motion {
                        (elapsed_secs * 140.0).rem_euclid(max_r * 1.15)
                    } else {
                        -999.0
                    };
                    let ox = f32::from(bounds.origin.x) + (w % step) * 0.5;
                    let oy = f32::from(bounds.origin.y) + (h % step) * 0.5;

                    for r in 0..=rows {
                        let y = oy + r as f32 * step;
                        let dy = y - cy;
                        if dy.abs() > max_r {
                            continue;
                        }
                        let dy_sq = dy * dy;
                        for c in 0..=cols {
                            let x = ox + c as f32 * step;
                            let dx = x - cx;
                            let dist_sq = dx * dx + dy_sq;
                            if dist_sq >= max_r_sq {
                                continue;
                            }
                            let dist = dist_sq.sqrt();
                            let falloff = (1.0 - dist / max_r).powf(1.85);
                            let ripple = if active && !reduce_motion {
                                let d = (dist - wave_front).abs();
                                let band = (1.0 - (d / 64.0).min(1.0)).powf(2.0);
                                band * (0.08 + voice * 0.14)
                            } else {
                                0.0
                            };
                            let alpha = (base_alpha * falloff + ripple * falloff).clamp(0.0, 0.36);
                            if alpha < 0.012 {
                                continue;
                            }
                            let rad = 1.0 + ripple * 1.4;
                            let col = hsla(dot_col.h, dot_col.s, dot_col.l, alpha);
                            paint_circle(window, px(x), px(y), px(rad), col);
                        }
                    }
                },
            )
            .size_full(),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn qoder_bezier_curves_satisfy_boundary_and_monotonicity() {
        for curve in [ease_out, ease_emphasized, ease_standard] {
            assert_eq!(curve(0.0), 0.0);
            assert_eq!(curve(1.0), 1.0);
            let mut prev = 0.0_f32;
            for i in 1..=20 {
                let t = i as f32 / 20.0;
                let y = curve(t);
                assert!(
                    y >= prev - 1e-4 && y <= 1.0 + 1e-4,
                    "curve not monotonic at t={t}: prev={prev}, y={y}"
                );
                prev = y;
            }
        }
        assert!(ease_emphasized(0.25) > ease_standard(0.25));
        assert!(ease_out(0.25) > ease_standard(0.25));
    }

    #[test]
    fn reduce_motion_snaps_progress_to_completion() {
        let now = Instant::now();
        assert_eq!(progress(now, DURATION_LAYOUT_MS, true), 1.0);
        assert_eq!(stagger_progress(now, 80.0, DURATION_FAST_MS, true), 1.0);
    }

    #[test]
    fn lerp_hsla_interpolates_shortest_hue_arc() {
        let a = hsla(0.95, 0.5, 0.5, 1.0);
        let b = hsla(0.05, 0.5, 0.5, 1.0);
        let mid = lerp_hsla(a, b, 0.5);
        assert!(mid.h < 0.02 || mid.h > 0.98, "unexpected hue {}", mid.h);
    }
}
