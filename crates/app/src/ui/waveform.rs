//! Qoder 0.6.11 同款声纹组件与浮窗微件（全 GPU SDF quad 胶囊绘制，零 CPU Path 细分）：
//! - `LevelHistory`: 真实麦克风 RMS 电平时间轴环形缓冲（快速上升、柔和衰减，70ms 节奏）
//! - `qoder_live_waveform`: 抗锯齿矢量胶囊时间轴声纹（`shape_timeline_volume` + 12px 双侧渐变淡出 + Qoder 语义色）
//! - `qoder_speech_indicator`: 4 柱 Qoder 微声纹指示器（收起胶囊与状态徽标用）
//! - `overlay_shadows` / `qoder_kbd`: 浮窗投影与 Qoder 风格快捷键帽
use crate::ui::motion::paint_capsule;
use gpui_kit::{
    Bounds, BoxShadow, ContentMask, Div, Hsla, IntoElement, ParentElement as _, Styled as _,
    canvas, div, hsla, point, px, size,
};
use qoder_design_gpui::QTheme;
use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// Qoder 0.6.11 LiveWaveform 更新节拍（70ms 一柱，平滑滚屏）
const STEP_INTERVAL: Duration = Duration::from_millis(70);
const HISTORY_CAPACITY: usize = 96;
const ATTACK: f32 = 0.84;
const RELEASE: f32 = 0.34;
const ACTIVE_THRESHOLD: f32 = 0.12;

/// Qoder 0.6.11 `shapeTimelineVolume` 曲线：过滤底噪并压缩动态范围
pub fn shape_timeline_volume(raw: f32) -> f32 {
    let n = ((raw * 1.05 - 0.07) / 0.93).clamp(0.0, 1.0);
    if n <= 0.0 {
        0.0
    } else {
        n.powf(0.8)
    }
}

/// 真实音频电平时间轴缓冲
#[derive(Clone, Debug)]
pub struct LevelHistory {
    samples: VecDeque<f32>,
    smoothed: f32,
    pending_peak: f32,
    last_step: Option<Instant>,
}

impl Default for LevelHistory {
    fn default() -> Self {
        Self::new()
    }
}

impl LevelHistory {
    pub fn new() -> Self {
        Self {
            samples: VecDeque::with_capacity(HISTORY_CAPACITY),
            smoothed: 0.0,
            pending_peak: 0.0,
            last_step: None,
        }
    }

    pub fn clear(&mut self) {
        self.samples.clear();
        self.smoothed = 0.0;
        self.pending_peak = 0.0;
        self.last_step = None;
    }

    /// 推入最新音频 RMS（0.0..=1.0），按 Qoder 70ms 节奏推进时间轴，保留峰值避免漏掉短促音节
    pub fn push(&mut self, raw: f32, now: Instant) {
        let shaped = shape_timeline_volume(raw.clamp(0.0, 1.0));
        self.pending_peak = self.pending_peak.max(shaped);
        let due = self
            .last_step
            .is_none_or(|t| now.saturating_duration_since(t) >= STEP_INTERVAL);
        if due {
            let target = self.pending_peak;
            self.pending_peak = 0.0;
            let rate = if target > self.smoothed {
                ATTACK
            } else {
                RELEASE
            };
            self.smoothed += (target - self.smoothed) * rate;
            if self.samples.len() == HISTORY_CAPACITY {
                self.samples.pop_front();
            }
            self.samples.push_back(self.smoothed);
            self.last_step = Some(now);
        }
    }

    /// 供测试或静态截图预填充自然声纹轨迹
    #[allow(dead_code)]
    pub fn seed(&mut self, values: &[f32]) {
        self.samples.clear();
        for &v in values.iter().take(HISTORY_CAPACITY) {
            let s = v.clamp(0.0, 1.0);
            self.samples.push_back(s);
            self.smoothed = s;
        }
        self.last_step = Some(Instant::now());
    }

    pub fn snapshot(&self) -> Vec<f32> {
        self.samples.iter().copied().collect()
    }

    /// 计算当前帧距上次步进的子步偏移（0.0..=1.0），用于 60fps 亚像素平滑左滑
    pub fn scroll_fraction(&self, now: Instant) -> f32 {
        let Some(last) = self.last_step else {
            return 0.0;
        };
        let frac = now.saturating_duration_since(last).as_secs_f32() / STEP_INTERVAL.as_secs_f32();
        frac.clamp(0.0, 1.0)
    }
}

/// Qoder 0.6.11 LiveWaveform：
/// - GPU SDF 抗锯齿垂直胶囊时间轴，实时音频从右侧平滑滑入
/// - 激活声柱采用当前 Qoder 主题 `primary`（Forest/Mint/Bee/Parchment 自适应）
/// - 静音/低电平基线采用 `text-tertiary` 静谧圆点，彻底告别彩虹霓虹色
/// - 左右 `12px` 柔和边缘淡出
pub fn qoder_live_waveform(
    ui: QTheme,
    levels: Vec<f32>,
    active: bool,
    scroll_frac: f32,
    elapsed_secs: f32,
    width: f32,
    height: f32,
) -> impl IntoElement {
    let active_color = ui.primary();
    let idle_base = ui.role("text-tertiary");
    let idle_color = hsla(
        idle_base.h,
        idle_base.s,
        idle_base.l,
        if ui.is_dark() { 0.42 } else { 0.48 },
    );

    div()
        .w(px(width))
        .h(px(height))
        .flex_shrink_0()
        .child(
            canvas(
                |_, _, _| {},
                move |bounds, _, window, _| {
                    let bar_w = px(2.4);
                    let gap = px(2.0);
                    let pitch = bar_w + gap;
                    let min_h = px(4.0);
                    let max_h = (bounds.size.height - px(2.0)).max(min_h);
                    let mid_y = bounds.origin.y + bounds.size.height / 2.0;
                    let fade_w = 12.0_f32.min(f32::from(bounds.size.width) * 0.28);

                    let count = ((f32::from(bounds.size.width) + f32::from(gap))
                        / f32::from(pitch))
                    .ceil()
                    .max(1.0) as usize
                        + 1;
                    let slide = if active && !levels.is_empty() {
                        (1.0 - scroll_frac.clamp(0.0, 1.0)) * f32::from(pitch)
                    } else {
                        0.0
                    };

                    window.with_content_mask(Some(ContentMask { bounds }), |window| {
                        for from_end in 0..count {
                            let right = bounds.right() - pitch * from_end as f32 + px(slide);
                            let left = right - bar_w;
                            if right <= bounds.left() || left >= bounds.right() {
                                continue;
                            }
                            let val = if active {
                                if let Some(idx) = levels.len().checked_sub(from_end + 1) {
                                    levels[idx]
                                } else {
                                    let phase = elapsed_secs * 2.8 - from_end as f32 * 0.45;
                                    0.04 + 0.03 * (phase.sin() * 0.5 + 0.5)
                                }
                            } else {
                                0.0
                            };

                            let is_loud = active && val > ACTIVE_THRESHOLD;
                            let h = if active {
                                (min_h + (max_h - min_h) * val.clamp(0.0, 1.0)).clamp(min_h, max_h)
                            } else {
                                min_h
                            };

                            let cx_pos = f32::from(left + bar_w / 2.0);
                            let dist_l = (cx_pos - f32::from(bounds.left())).max(0.0);
                            let dist_r = (f32::from(bounds.right()) - cx_pos).max(0.0);
                            let edge_alpha = if fade_w > 0.5 {
                                (dist_l / fade_w).min(dist_r / fade_w).clamp(0.0, 1.0)
                            } else {
                                1.0
                            };
                            if edge_alpha <= 0.02 {
                                continue;
                            }

                            let base = if is_loud { active_color } else { idle_color };
                            let col = hsla(base.h, base.s, base.l, base.a * edge_alpha);
                            let rect = Bounds::new(point(left, mid_y - h / 2.0), size(bar_w, h));
                            paint_capsule(window, rect, col);
                        }
                    });
                },
            )
            .size_full(),
        )
}

/// Qoder 4 柱微声纹指示器（参考 `gpui-component::speech::SpeechIndicator`）：
/// 适用于收起态小胶囊、麦克风状态徽标等紧凑位置
pub fn qoder_speech_indicator(
    color: Hsla,
    level: f32,
    active: bool,
    elapsed_secs: f32,
    box_size: f32,
) -> impl IntoElement {
    const WEIGHTS: [f32; 4] = [0.62, 1.0, 0.84, 0.52];
    const PHASES: [f32; 4] = [0.0, 0.9, 1.7, 2.5];
    let shaped = if active {
        shape_timeline_volume(level)
    } else {
        0.0
    };

    div()
        .w(px(box_size))
        .h(px(box_size))
        .flex_shrink_0()
        .child(
            canvas(
                |_, _, _| {},
                move |bounds, _, window, _| {
                    let side = bounds.size.width.min(bounds.size.height);
                    let bar_w = (side * 0.13).clamp(px(2.0), px(3.0));
                    let gap = (side * 0.11).clamp(px(1.6), px(2.5));
                    let max_h = side * 0.72;
                    let total = bar_w * 4.0 + gap * 3.0;
                    let left = bounds.center().x - total / 2.0;
                    let mid_y = bounds.center().y;

                    for ix in 0..4 {
                        let ratio = if active {
                            let breath = 0.18
                                + 0.12 * ((elapsed_secs * 3.2 + PHASES[ix]).sin() * 0.5 + 0.5);
                            let voice = shaped
                                * WEIGHTS[ix]
                                * (0.78 + 0.22 * (elapsed_secs * 7.5 + PHASES[ix]).sin());
                            voice.max(breath).clamp(0.0, 1.0)
                        } else {
                            WEIGHTS[ix] * 0.35
                        };
                        let h = (bar_w + (max_h - bar_w) * ratio).clamp(bar_w, max_h);
                        let rect = Bounds::new(
                            point(left + (bar_w + gap) * ix as f32, mid_y - h / 2.0),
                            size(bar_w, h),
                        );
                        paint_capsule(window, rect, color);
                    }
                },
            )
            .size_full(),
        )
}

/// Qoder 透明浮窗专用多层柔和投影（在 DirectComposition 透明表面上绘制，彻底替代 DWM 矩形阴影）
pub fn overlay_shadows(ui: QTheme) -> Vec<BoxShadow> {
    if ui.is_dark() {
        vec![
            BoxShadow {
                color: hsla(0.0, 0.0, 0.0, 0.40),
                offset: point(px(0.0), px(5.0)),
                blur_radius: px(14.0),
                spread_radius: px(-2.0),
                inset: false,
            },
            BoxShadow {
                color: hsla(0.0, 0.0, 0.0, 0.28),
                offset: point(px(0.0), px(2.0)),
                blur_radius: px(4.0),
                spread_radius: px(0.0),
                inset: false,
            },
        ]
    } else {
        vec![
            BoxShadow {
                color: hsla(0.0, 0.0, 0.0, 0.11),
                offset: point(px(0.0), px(5.0)),
                blur_radius: px(14.0),
                spread_radius: px(-3.0),
                inset: false,
            },
            BoxShadow {
                color: hsla(0.0, 0.0, 0.0, 0.06),
                offset: point(px(0.0), px(1.5)),
                blur_radius: px(4.0),
                spread_radius: px(0.0),
                inset: false,
            },
        ]
    }
}

/// Qoder 风格克制快捷键帽（替代旧版厚重 `Kbd`）
pub fn qoder_kbd(ui: QTheme, text: impl Into<String>) -> Div {
    div()
        .px(ui.s(5.0))
        .min_h(ui.ctrl_h(18.0, 10.5))
        .rounded(ui.s(5.0))
        .bg(ui.surface())
        .border_1()
        .border_color(ui.border())
        .flex()
        .items_center()
        .justify_center()
        .text_size(ui.fs(10.5))
        .line_height(ui.fs(12.0))
        .text_color(ui.subtle())
        .child(text.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shape_volume_filters_noise_floor() {
        assert_eq!(shape_timeline_volume(0.0), 0.0);
        assert_eq!(shape_timeline_volume(0.05), 0.0);
        assert!(shape_timeline_volume(0.35) > 0.3);
        assert!((shape_timeline_volume(1.0) - 1.0).abs() < 1e-4);
    }

    #[test]
    fn level_history_preserves_peaks_and_bounds_capacity() {
        let mut hist = LevelHistory::new();
        let start = Instant::now();
        for i in 0..120u64 {
            hist.push(0.5, start + Duration::from_millis(i * 80));
        }
        assert_eq!(hist.snapshot().len(), HISTORY_CAPACITY);
        assert!(hist.snapshot().last().copied().unwrap_or(0.0) > 0.4);
    }
}
