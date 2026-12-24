//! Native GPUI bindings for Qoder Design Kit. All sizes are logical pixels.
//!
//! ```
//! use qoder_design_gpui::{QTheme, Platform};
//! let theme = QTheme::new("forest-light", Platform::Linux).unwrap();
//! assert_eq!(theme.source().color("primary").unwrap().rgba(), [75, 111, 90, 255]);
//! assert_eq!(theme.toggled().id(), "forest-dark");
//! ```
#![forbid(unsafe_code)]

mod theme;
pub use gpui_kit as gpui;
pub use gpui_kit::component;
pub use qoder_design_kit::{
    self as design, Color, ICONS, Platform, Size, State, SwitchSize, THEMES, metrics,
};
pub use theme::*;

/// Initialize GPUI Kit and install a palette before opening the first window.
/// For a host that already calls `gpui_kit::init`, only call [`QTheme::apply`].
pub fn init(cx: &mut gpui::App, theme: QTheme) {
    gpui_kit::init(cx);
    theme.apply(cx);
}

/// Build an application with the assets used by stock GPUI Kit controls.
pub fn application() -> gpui::Application {
    gpui_kit::application().with_assets(gpui_kit::assets::Assets)
}

mod controls;
pub use controls::*;
mod layout;
pub use layout::*;
mod select;
pub use select::SelectOption;

