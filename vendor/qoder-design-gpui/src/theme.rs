use crate::{Color, Platform, design, metrics};
use gpui_kit::{
    App, BoxShadow, Global, Hsla, Pixels,
    component::{Theme, ThemeMode},
    point, px, rgba,
};

/// Convert a straight-alpha `0xRRGGBBAA` token into a GPUI color.
pub fn color(token: Color) -> Hsla {
    rgba(token.0).into()
}

pub(crate) fn dp(value: u16) -> Pixels {
    px(f32::from(value))
}

/// A palette and a platform, independent of any particular GPUI window.
#[derive(Clone, Copy, Debug)]
pub struct QTheme {
    source: &'static design::Theme,
    platform: Platform,
    ui_scale: f32,
    font_scale: f32,
}
impl Global for QTheme {}

impl Default for QTheme {
    fn default() -> Self {
        Self::native("forest-light").expect("built-in forest theme")
    }
}

impl QTheme {
    pub fn new(id: &str, platform: Platform) -> Option<Self> {
        design::theme(id).map(|source| Self {
            source,
            platform,
            ui_scale: 1.0,
            font_scale: 1.0,
        })
    }

    /// Linux has its own window metrics. Other systems use the desktop baseline.
    pub fn native(id: &str) -> Option<Self> {
        Self::new(
            id,
            if cfg!(target_os = "linux") {
                Platform::Linux
            } else {
                Platform::Windows
            },
        )
    }

    pub fn with_platform(self, platform: Platform) -> Self {
        Self { platform, ..self }
    }
    pub fn with_ui_scale(self, ui_scale: f32) -> Self {
        Self {
            ui_scale: ui_scale.clamp(0.75, 1.75),
            ..self
        }
    }
    pub fn with_font_scale(self, font_scale: f32) -> Self {
        Self {
            font_scale: font_scale.clamp(0.75, 1.75),
            ..self
        }
    }
    pub fn ui_scale(self) -> f32 {
        self.ui_scale
    }
    pub fn font_scale(self) -> f32 {
        self.font_scale
    }
    pub fn text_scale(self) -> f32 {
        self.ui_scale * self.font_scale
    }
    /// Scale a layout/spacing/dimension metric by `ui_scale`.
    pub fn s(self, value: f32) -> Pixels {
        px((value * self.ui_scale).max(0.0))
    }
    /// Scale a typography metric (font size / line height) by `ui_scale * font_scale`.
    pub fn fs(self, value: f32) -> Pixels {
        px((value * self.ui_scale * self.font_scale).max(1.0))
    }
    /// Control height that scales with `ui_scale` and expands gently if `font_scale` is large.
    pub fn ctrl_h(self, base_h: f32, base_font: f32) -> Pixels {
        let by_ui = base_h * self.ui_scale;
        let by_font = base_font * self.text_scale() + 10.0 * self.ui_scale;
        px(by_ui.max(by_font))
    }
    pub fn platform(self) -> Platform {
        self.platform
    }
    pub fn source(self) -> &'static design::Theme {
        self.source
    }
    pub fn id(self) -> &'static str {
        self.source.id
    }
    pub fn is_dark(self) -> bool {
        self.source.dark
    }
    pub fn radius(self) -> Pixels {
        self.s(f32::from(self.platform.content_radius()))
    }

    /// Pair the four theme families. The standalone `light` uses forest in dark mode.
    pub fn toggled(self) -> Self {
        let other = match self.id() {
            "forest-dark" => "forest-light",
            "mint-light" => "mint-dark",
            "mint-dark" => "mint-light",
            "bee-light" => "bee-dark",
            "bee-dark" => "bee-light",
            "light-parchment" => "parchment-dark",
            "parchment-dark" => "light-parchment",
            _ => "forest-dark",
        };
        Self::new(other, self.platform)
            .expect("paired theme")
            .with_ui_scale(self.ui_scale)
            .with_font_scale(self.font_scale)
    }

    /// All design roles are addressable. Unknown user-supplied names return `None`.
    pub fn get(self, role: &str) -> Option<Hsla> {
        self.source.color_on(self.platform, role).map(color)
    }

    /// Use for known, versioned design roles. Panics for an unknown name.
    pub fn role(self, role: &str) -> Hsla {
        self.get(role)
            .unwrap_or_else(|| panic!("unknown Qoder design role: {role}"))
    }
    pub fn text(self) -> Hsla {
        self.role("text")
    }
    pub fn subtle(self) -> Hsla {
        self.role("text-secondary")
    }
    pub fn border(self) -> Hsla {
        self.role("border-tertiary")
    }
    pub fn surface(self) -> Hsla {
        self.role("content")
    }
    pub fn primary(self) -> Hsla {
        self.role("primary")
    }
    /// Stable fallback for windows without compositor transparency.
    pub fn opaque_shell(self) -> Hsla {
        let desktop = color(self.source.color("shell").expect("desktop shell"));
        self.role("bg-layout")
            .blend(desktop)
            .blend(self.role("shell"))
    }

    /// Preserves offsets, spread and inset flags for all six shadow recipes.
    pub fn shadows(self, role: &str) -> Option<Vec<BoxShadow>> {
        self.source.shadow(role).map(|layers| {
            layers
                .iter()
                .map(|s| BoxShadow {
                    color: color(s.color),
                    offset: point(px(s.x.into()), px(s.y.into())),
                    blur_radius: dp(s.blur),
                    spread_radius: px(s.spread.into()),
                    inset: s.inset,
                })
                .collect()
        })
    }

    /// Load the selected mode first, then update the shared Component and Base tokens.
    pub fn apply(self, cx: &mut App) {
        let mode = if self.is_dark() {
            ThemeMode::Dark
        } else {
            ThemeMode::Light
        };
        cx.set_global(self);
        Theme::change(mode, None, cx);
        Theme::update(cx, |t| {
            t.font_size = self.fs(f32::from(metrics::FONT_LABEL));
            t.mono_font_size = self.fs(12.5);
            t.radius = self.s(f32::from(metrics::RADII_LG));
            t.radius_lg = self.s(f32::from(metrics::RADII_XL));
            t.window_radius = self.radius();
            let c = &mut t.colors;
            macro_rules! map {
                ($($role:literal => $($field:ident),+;)+) => { $( {
                    let value = self.role($role);
                    $(c.$field = value;)+
                } )+ };
            }
            map! {
                "content" => background, list, table, tab_active, button, group_box, accordion;
                "bg-elevated" => popover;
                "bg-layout" => table_head, table_foot, list_head, tab_bar, status_bar, description_list_label;
                "bg-mask" => overlay;
                "text" => foreground, group_box_foreground, secondary_foreground, button_foreground, button_secondary_foreground, popover_foreground, accent_foreground, tab_active_foreground, sidebar_foreground, sidebar_accent_foreground;
                "text-secondary" => muted_foreground, table_head_foreground, table_foot_foreground, tab_foreground, description_list_label_foreground;
                "border-tertiary" => border, input, sidebar_border, window_border, title_bar_border, status_bar_border, table_row_border, chart_grid;
                "primary" => primary, sidebar_primary, caret, progress_bar, slider_bar, drag_border;
                "primary-hover" => primary_hover, link_hover;
                "primary-active" => primary_active, link_active;
                "primary-text" => list_highlight_foreground;
                "primary-border" => list_active_border, table_active_border, ring;
                "primary-bg" => list_active, table_active, drop_target;
                "primary-bg-hover" => selection;
                "action-fill" => button_primary;
                "action-active" => button_primary_active;
                "action-hover" => button_primary_hover;
                "action-text" => button_primary_foreground, primary_foreground, sidebar_primary_foreground, slider_thumb, switch_thumb;
                "switch-off-bg" => switch;
                "link" => link;
                "sidebar-active" => sidebar_accent;
                "sidebar-hover" => table_hover, list_hover, button_hover, accent;
                "fill" => scrollbar_thumb_hover, button_secondary_active, secondary_active;
                "fill-secondary" => scrollbar_thumb, button_active, button_secondary_hover, secondary_hover;
                "fill-tertiary" => muted, skeleton, button_secondary, secondary, tab_bar_segmented;
                "fill-quaternary" => scrollbar, table_even, list_even, tab;
                "error" => danger, button_danger, red, chart_bearish;
                "error-hover" => danger_hover, button_danger_hover;
                "error-border-hover" => danger_active, button_danger_active;
                "error-bg" => red_light;
                "success" => success, button_success, green, chart_bullish, chart_1;
                "success-hover" => success_hover, button_success_hover;
                "success-border-hover" => success_active, button_success_active;
                "success-bg" => green_light;
                "info" => info, button_info, blue, chart_2;
                "info-hover" => info_hover, button_info_hover;
                "info-border-hover" => info_active, button_info_active;
                "info-bg" => blue_light;
                "warning" => warning, button_warning, yellow, chart_3;
                "warning-hover" => warning_hover, button_warning_hover;
                "warning-border" => warning_active, button_warning_active;
                "warning-bg" => yellow_light;
                "accent-purple" => magenta, chart_4;
                "accent-purple-bg" => magenta_light;
                "accent-teal" => cyan, chart_5;
                "accent-teal-bg" => cyan_light;
            }
            c.sidebar = self.opaque_shell();
            c.title_bar = c.sidebar;
        });
    }
}

/// Get the application palette in any render method.
pub trait QThemeExt {
    fn qoder(&self) -> QTheme;
}
impl QThemeExt for App {
    fn qoder(&self) -> QTheme {
        self.try_global::<QTheme>().copied().unwrap_or_default()
    }
}
