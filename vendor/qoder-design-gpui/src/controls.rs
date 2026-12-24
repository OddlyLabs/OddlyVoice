use crate::{QTheme, Size, State, SwitchSize, color, design, metrics};
use gpui_kit::{
    AnimationExt as _, App, Div, ElementId, Entity, Focusable, Hsla, SharedString,
    SpringAnimation, SpringConfig, Window,
    base::{Button, Switch},
    component::{
        Icon,
        checkbox::Checkbox,
        input::{Input, InputState, Textarea, TextareaState},
        progress::Progress,
        slider::{Slider, SliderState},
        tooltip::Tooltip,
    },
    div,
    prelude::*,
    px,
};

/// Embedded Tabler SVG, tinted by the surrounding text color.
pub fn try_icon(name: &str) -> Option<Icon> {
    design::icon(name).map(|data| Icon::default().data(data.as_bytes()).size(px(16.)))
}

/// Render an icon or a question mark for an unknown name.
pub fn icon(name: &str) -> Icon {
    try_icon(name).unwrap_or_else(|| try_icon("question-mark").unwrap())
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum Variant {
    #[default]
    Primary,
    Secondary,
    Outline,
    Ghost,
    Danger,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Neutral,
    Accent,
    Success,
    Warning,
    Danger,
    Info,
}

impl QTheme {
    /// A native, keyboard-activatable Base button. Add children and `.on_click(...)`.
    pub fn button(self, id: impl Into<ElementId>, variant: Variant, size: Size) -> Button {
        let style = self.source().primary_button(size, State::Idle);
        let disabled = self.source().primary_button(size, State::Disabled);
        let clear = gpui_kit::transparent_black();
        let (bg, ink, hover, active, line) = match variant {
            Variant::Primary => (
                color(style.fill),
                color(style.text),
                color(self.source().primary_button(size, State::Hover).fill),
                color(self.source().primary_button(size, State::Pressed).fill),
                clear,
            ),
            Variant::Secondary => (
                self.role("fill-tertiary"),
                self.text(),
                self.role("fill-secondary"),
                self.role("fill"),
                clear,
            ),
            Variant::Outline => (
                self.surface(),
                self.text(),
                self.role("fill-quaternary"),
                self.role("fill-tertiary"),
                self.border(),
            ),
            Variant::Ghost => (
                clear,
                self.text(),
                self.role("sidebar-hover"),
                self.role("fill-secondary"),
                clear,
            ),
            Variant::Danger => (
                self.role("error-bg"),
                self.role("error"),
                self.role("error-bg-hover"),
                self.role("error-border"),
                self.role("error-border"),
            ),
        };
        Button::new(id)
            .flex_shrink_0()
            .gap(self.s(6.))
            .h(self.ctrl_h(f32::from(style.height), f32::from(style.font_size)))
            .px(self.s(f32::from(style.padding_x)))
            .text_size(self.fs(f32::from(style.font_size)))
            .rounded(self.s(f32::from(style.radius)))
            .whitespace_nowrap()
            .border_1()
            .border_color(line)
            .bg(bg)
            .text_color(ink)
            .cursor_pointer()
            .hover(move |s| s.bg(hover))
            .active(move |s| s.bg(active))
            .focus_visible(move |s| {
                s.border_color(self.role("primary-border-hover"))
                    .shadow(self.shadows("shadow-focus").unwrap())
            })
            .styles(|s| s.disabled(|s| s.opacity(disabled.opacity).cursor_default()))
    }

    pub fn primary_button(
        self,
        id: impl Into<ElementId>,
        label: impl Into<SharedString>,
    ) -> Button {
        let label = label.into();
        self.button(id, Variant::Primary, Size::Medium)
            .accessibility_label(label.clone())
            .child(label)
    }

    pub fn icon_button(
        self,
        id: impl Into<ElementId>,
        name: &str,
        label: impl Into<SharedString>,
    ) -> Button {
        let label = label.into();
        self.button(id, Variant::Ghost, Size::Medium)
            .w(self.ctrl_h(
                f32::from(metrics::BUTTON_HEIGHTS[1]),
                f32::from(metrics::FONT_LABEL),
            ))
            .px_0()
            .rounded(self.s(f32::from(metrics::RADII_LG)))
            .accessibility_label(label.clone())
            .tooltip(move |window, cx| Tooltip::new(label.clone()).build(window, cx))
            .child(icon(name).size(self.s(16.)))
    }

    /// A controlled switch. The owner writes the value reported by `on_change`.
    pub fn switch(
        self,
        id: impl Into<ElementId>,
        label: impl Into<SharedString>,
        size: SwitchSize,
        checked: bool,
    ) -> Switch {
        self.switch_with_state(id, label, size, checked, false)
    }

    pub fn switch_with_state(
        self,
        id: impl Into<ElementId>,
        label: impl Into<SharedString>,
        size: SwitchSize,
        checked: bool,
        disabled: bool,
    ) -> Switch {
        let style = |state| self.source().switch(size, checked, state);
        let off_idle = self.source().switch(size, false, State::Idle);
        let on_idle = self.source().switch(size, true, State::Idle);
        let track = style(if disabled {
            State::Disabled
        } else {
            State::Idle
        });
        let hover = style(State::Hover);
        let pressed = style(State::Pressed);
        let scale = self.ui_scale();
        let off_x = f32::from(off_idle.thumb_x) * scale;
        let on_x = f32::from(on_idle.thumb_x) * scale;
        let base_w = f32::from(off_idle.thumb_width) * scale;
        let attract_w = (f32::from(pressed.thumb_width) * scale).max(base_w);
        let target = if checked { 1.0_f32 } else { 0.0_f32 };
        let spring = SpringAnimation::new(SpringConfig::new(620.0, 46.0, 1.0))
            .to(target)
            .with_epsilon(0.002);
        Switch::new(id)
            .checked(checked)
            .disabled(disabled)
            .accessibility_label(label)
            .group("qdk-switch")
            .relative()
            .flex()
            .flex_shrink_0()
            .w(self.s(f32::from(track.width)))
            .h(self.s(f32::from(track.height)))
            .rounded_full()
            .border_1()
            .bg(color(track.track))
            .styles(|s| s.disabled(|s| s.opacity(track.opacity)))
            .border_color(color(track.border))
            .when(!disabled, |s| {
                s.cursor_pointer().focus_visible(|s| {
                    s.border_color(color(style(State::Focus).border))
                        .shadow(self.shadows("shadow-focus").unwrap())
                })
            })
            .child(
                div()
                    .id("thumb")
                    .absolute()
                    .rounded_full()
                    .bg(color(track.thumb))
                    .top(self.s(1.))
                    .h(self.s(f32::from(track.thumb_height)))
                    .when(!disabled, |s| {
                        s.group_hover("qdk-switch", |s| {
                            s.left(self.s(f32::from(hover.thumb_x)))
                                .w(self.s(f32::from(hover.thumb_width)))
                        })
                        .group_active("qdk-switch", |s| {
                            s.left(self.s(f32::from(pressed.thumb_x)))
                                .w(self.s(f32::from(pressed.thumb_width)))
                        })
                    })
                    .with_spring("qdk-switch-thumb-spring", spring, move |el, p| {
                        let t = p.clamp(0.0, 1.0);
                        // Qoder switch thumb attraction stretch: elongates subtly mid-flight,
                        // settles cleanly to exact rest geometry at t=0 and t=1.
                        let mid = (4.0 * t * (1.0 - t)).clamp(0.0, 1.0);
                        let stretch = (attract_w - base_w) * mid * 0.72;
                        let w = base_w + stretch;
                        let min_x = off_x;
                        let max_x = (on_x + base_w - w).max(min_x);
                        let left = (off_x + (on_x - off_x) * t - stretch * 0.5).clamp(min_x, max_x);
                        el.left(px(left)).w(px(w))
                    }),
            )
    }

    pub fn checkbox(
        self,
        id: impl Into<ElementId>,
        label: impl Into<SharedString>,
        checked: bool,
    ) -> Checkbox {
        let label: SharedString = label.into();
        Checkbox::new(id)
            .checked(checked)
            .accessibility_label(label.clone())
            .label(label)
    }

    /// Wrap the real GPUI text editor. The `InputState` survives theme changes.
    pub fn input(
        self,
        id: impl Into<ElementId>,
        state: &Entity<InputState>,
        label: impl Into<SharedString>,
    ) -> QInput {
        QInput {
            theme: self,
            id: id.into(),
            state: state.clone(),
            size: Size::Medium,
            input: Input::new(state).aria_label(label),
            disabled: false,
            invalid: false,
        }
    }

    /// A clearable search field. Set its placeholder on the persistent
    /// `InputState` and subscribe to `InputEvent::Change` to filter results.
    pub fn search_input(
        self,
        id: impl Into<ElementId>,
        state: &Entity<InputState>,
        label: impl Into<SharedString>,
    ) -> QInput {
        self.input(id, state, label)
            .prefix(icon("search").text_color(self.subtle()))
            .cleanable(true)
    }

    pub fn textarea(
        self,
        state: &Entity<TextareaState>,
        label: impl Into<SharedString>,
    ) -> Textarea {
        Textarea::new(state)
            .aria_label(label)
            .rounded(self.s(f32::from(metrics::RADII_XL)))
            .border_color(self.border())
            .bg(self.role("bg-container"))
            .text_size(self.fs(f32::from(metrics::FONT_BODY)))
    }

    /// Use a shared slider state so pointer and keyboard input survive a redraw.
    pub fn slider(self, state: &Entity<SliderState>, label: impl Into<SharedString>) -> Slider {
        Slider::new(state).accessibility_label(label)
    }

    /// A determinate progress bar, expressed in percent.
    pub fn progress(
        self,
        id: impl Into<ElementId>,
        label: impl Into<SharedString>,
        percent: f32,
    ) -> Progress {
        let value = if percent.is_finite() {
            percent.clamp(0., 100.)
        } else {
            0.
        };
        Progress::new(id)
            .color(self.primary())
            .value(value)
            .accessibility_label(label)
    }

    /// Background and foreground for low-emphasis status indicators.
    pub fn tone(self, tone: Tone) -> (Hsla, Hsla) {
        let (bg, ink) = match tone {
            Tone::Neutral => ("fill-tertiary", "text-secondary"),
            Tone::Accent => ("primary-bg", "primary-text"),
            Tone::Success => ("success-bg", "success"),
            Tone::Warning => ("warning-bg", "warning"),
            Tone::Danger => ("error-bg", "error"),
            Tone::Info => ("info-bg", "info"),
        };
        (self.role(bg), self.role(ink))
    }

    pub fn badge(self, label: impl Into<SharedString>, tone: Tone) -> Div {
        let (bg, ink) = self.tone(tone);
        div()
            .flex()
            .items_center()
            .gap(self.s(5.))
            .px(self.s(8.))
            .min_h(self.ctrl_h(22., f32::from(metrics::FONT_CAPTION)))
            .rounded_full()
            .bg(bg)
            .text_color(self.text())
            .text_size(self.fs(f32::from(metrics::FONT_CAPTION)))
            .whitespace_nowrap()
            .child(div().size(self.s(6.)).rounded_full().bg(ink))
            .child(label.into())
    }
}

#[derive(gpui_kit::IntoElement)]
pub struct QInput {
    theme: QTheme,
    id: ElementId,
    state: Entity<InputState>,
    input: Input,
    size: Size,
    disabled: bool,
    invalid: bool,
}
impl QInput {
    pub fn size(mut self, size: Size) -> Self {
        self.size = size;
        self
    }
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }
    /// Draw an error border. The owner supplies the validation message.
    pub fn invalid(mut self, invalid: bool) -> Self {
        self.invalid = invalid;
        self
    }
    pub fn readonly(mut self, readonly: bool) -> Self {
        self.input = self.input.readonly(readonly);
        self
    }
    pub fn prefix(mut self, item: impl IntoElement) -> Self {
        self.input = self.input.prefix(item);
        self
    }
    pub fn suffix(mut self, item: impl IntoElement) -> Self {
        self.input = self.input.suffix(item);
        self
    }
    pub fn cleanable(mut self, clear: bool) -> Self {
        self.input = self.input.cleanable(clear);
        self
    }
}
impl RenderOnce for QInput {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let focused = !self.disabled && self.state.focus_handle(cx).is_focused(window);
        let state = if self.disabled {
            State::Disabled
        } else if focused {
            State::Focus
        } else {
            State::Idle
        };
        let ui = self.theme;
        let style = ui.source().input(self.size, state);
        let hover = ui.source().input(self.size, State::Hover);
        div()
            .h(ui.ctrl_h(f32::from(style.height), f32::from(style.font_size)))
            .w_full()
            .flex_shrink_0()
            .rounded(ui.s(f32::from(style.radius)))
            .bg(color(style.fill))
            .border_1()
            .border_color(color(style.border))
            .when(focused, |el| el.shadow(ui.shadows("shadow-focus").unwrap()))
            .when(self.invalid && !self.disabled, |el| {
                el.border_color(ui.role("error"))
            })
            .when(state == State::Idle && !self.invalid, |el| {
                el.hover(|s| s.border_color(color(hover.border)))
            })
            .child(
                self.input
                    .id(self.id)
                    .appearance(false)
                    .disabled(self.disabled)
                    .min_h_0()
                    .h_full()
                    .py_0()
                    .px(ui.s(f32::from(style.padding_x)))
                    .text_size(ui.fs(f32::from(style.font_size))),
            )
    }
}
