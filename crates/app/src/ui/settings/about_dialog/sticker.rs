use super::*;
use crate::assets::{BlinkFrame, LogoVariant};
use gpui_kit::{
    BoxShadow, CursorStyle, DevicePixels, ImageSource, MouseButton, MouseMoveEvent, Pixels,
    SvgSize, size,
};

// 100px 感应区内保留透明边距。圆角方形的顶部较宽，按实际翻出的纸背面积
// （约 1000 / 2000 平方像素）匹配原版，折线位置以可见图标高度为基准。
const ICON_SIZE: f32 = 78.;
const HOVER: f32 = 18.;
const PRESSED: f32 = 35.;

pub(super) struct Sticker {
    fold: Transition,
    rotation: Transition,
    drag_x: Option<Pixels>,
}

impl Default for Sticker {
    fn default() -> Self {
        Self {
            fold: Transition::settled(0., 600.),
            rotation: Transition::settled(0., 150.),
            drag_x: None,
        }
    }
}

fn ease(t: f32) -> f32 {
    motion::cubic_bezier(0., 0., 0.58, 1., t)
}

impl Sticker {
    fn release(&mut self, inside: bool, reduce: bool) {
        self.drag_x = None;
        self.fold
            .animate_to(if inside { HOVER } else { 0. }, ease, reduce);
        self.rotation.duration_ms = 800.;
        self.rotation.animate_to(0., motion::ease_out, reduce);
    }
}

impl SettingsView {
    pub(super) fn about_sticker(
        &self,
        sticker: &Sticker,
        ui: QTheme,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let variant = if ui.is_dark() {
            LogoVariant::FullDark
        } else {
            LogoVariant::FullLight
        };
        let reduce = cx.reduce_motion();
        let fold = sticker.fold.value(ease, reduce);
        let angle = sticker.rotation.value(motion::ease_out, reduce);
        if self.window_visible
            && (sticker.fold.is_active(reduce) || sticker.rotation.is_active(reduce))
        {
            w.request_animation_frame();
        }
        let width = f32::from(ui.s(ICON_SIZE));
        let (logo, width) = crate::assets::brand_logo(variant, self.logo_frame, width, w, cx);
        let dragging = sticker.drag_x.is_some();
        let el = div()
            .id("about-sticker")
            .relative()
            .flex_shrink_0()
            .size(ui.s(100.))
            .flex()
            .items_center()
            .justify_center()
            .cursor(if dragging {
                CursorStyle::ClosedHand
            } else {
                CursorStyle::OpenHand
            })
            .on_hover(cx.listener(|v, hover: &bool, _, cx| {
                if let Some(state) = &mut v.about_dialog
                    && state.sticker.drag_x.is_none()
                {
                    state.sticker.fold.animate_to(
                        if *hover { HOVER } else { 0. },
                        ease,
                        cx.reduce_motion(),
                    );
                    cx.notify();
                }
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|v, event: &gpui_kit::MouseDownEvent, _, cx| {
                    if let Some(state) = &mut v.about_dialog {
                        state.sticker.drag_x = Some(event.position.x);
                        state
                            .sticker
                            .fold
                            .animate_to(PRESSED, ease, cx.reduce_motion());
                        cx.stop_propagation();
                        cx.notify();
                    }
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|v, _, _, cx| v.release_sticker(true, cx)),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|v, _, _, cx| v.release_sticker(false, cx)),
            )
            .on_mouse_move(cx.listener(|v, event: &MouseMoveEvent, _, cx| {
                if let Some(state) = &mut v.about_dialog {
                    let sticker = &mut state.sticker;
                    if let Some(last) = sticker.drag_x {
                        if event.pressed_button != Some(MouseButton::Left) {
                            sticker.release(true, cx.reduce_motion());
                        } else if !cx.reduce_motion() {
                            let dx = f32::from(event.position.x - last);
                            sticker.drag_x = Some(event.position.x);
                            sticker.rotation.duration_ms = 150.;
                            sticker.rotation.animate_to(
                                (dx * 0.4).clamp(-24., 24.),
                                motion::ease_out,
                                false,
                            );
                        }
                    }
                    cx.notify();
                }
            }));
        #[cfg(feature = "screenshots")]
        let el = el.test_support();
        let face = div().size(px(width));
        if fold == 0. && angle == 0. {
            return el.child(
                face.rounded(px(width * 0.225))
                    .shadow(vec![
                        BoxShadow::new(ui.s(2.), ui.s(4.), hsla(0., 0., 0., 0.12))
                            .blur_radius(ui.s(0.72)),
                    ])
                    .child(img(logo).size_full()),
            );
        }
        let ImageSource::Render(original) = logo else {
            return el.child(img(logo).size(px(width)));
        };
        let frame = self.logo_frame;
        el.child(
            gpui_kit::canvas(
                |_, _, _| (),
                move |bounds, _, w, cx| {
                    let pointer = w.mouse_position() - bounds.origin;
                    let x = (f32::from(pointer.x) * 100. / width).clamp(0., 100.);
                    let y = (f32::from(pointer.y) * 100. / width).clamp(0., 100.);
                    let svg = folded_svg(variant, frame, fold, angle, x, y);
                    let renderer = cx.svg_renderer();
                    let side = DevicePixels((width * w.scale_factor() * 1.5).round() as i32);
                    if let Ok(parsed) = renderer.parse_svg(svg.as_bytes())
                        && let Ok(image) =
                            renderer.render_parsed(&parsed, SvgSize::ExactSize(size(side, side)))
                    {
                        let expanded = bounds.dilate(px(width * 0.25));
                        let _ =
                            w.paint_image(expanded, expanded, Default::default(), image, 0, false);
                    } else {
                        let _ =
                            w.paint_image(bounds, bounds, Default::default(), original, 0, false);
                    }
                },
            )
            .size(px(width)),
        )
    }

    fn release_sticker(&mut self, inside: bool, cx: &mut Context<Self>) {
        if let Some(state) = &mut self.about_dialog
            && state.sticker.drag_x.is_some()
        {
            state.sticker.release(inside, cx.reduce_motion());
            cx.notify();
        }
    }
}

// 折线下方保留正面。上方的圆角轮廓沿折线镜像，纸背高度与揭开的高度相等。
fn folded_svg(
    variant: LogoVariant,
    frame: BlinkFrame,
    fold: f32,
    angle: f32,
    x: f32,
    y: f32,
) -> String {
    // 源 SVG 画布为 512 × 512，折线与指针坐标均归一化为百分比。
    let logo = variant.svg(frame);
    format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="-25 -25 150 150">
      <defs>
        <clipPath id="fold"><rect x="-10" y="{fold}" width="120" height="120"/></clipPath>
        <radialGradient id="paper" gradientUnits="userSpaceOnUse" cx="{x}" cy="{y}" r="68">
          <stop stop-color="#f3f3f3"/><stop offset="1" stop-color="#b3b3b3"/>
        </radialGradient>
        <radialGradient id="light" gradientUnits="userSpaceOnUse" cx="{x}" cy="{y}" r="60">
          <stop stop-color="white" stop-opacity=".08"/><stop offset="1" stop-color="white" stop-opacity="0"/>
        </radialGradient>
      </defs>
      <g transform="rotate({angle} 50 50)" clip-path="url(#fold)">
        <rect x="2" y="4" width="100" height="100" rx="22.5" opacity=".12"/>
        <g transform="scale({scale})">{logo}</g>
        <rect width="100" height="100" rx="22.5" fill="url(#light)"/>
        <rect y="{back}" width="100" height="100" rx="22.5" fill="url(#paper)"/>
      </g>
    </svg>"##,
        scale = 100. / 512.,
        back = 2. * fold - 100.
    )
}
