use crate::{QTheme, Size, Variant, icon, metrics, theme::dp};
use gpui_kit::{Div, ElementId, SharedString, base::Button, div, prelude::*, px};

/// A horizontal stack with vertically centered children.
pub fn row() -> Div {
    div().flex().flex_row().items_center()
}
/// A vertical stack. Use `.gap(px(...))` to customize spacing.
pub fn column() -> Div {
    div().flex().flex_col()
}

impl QTheme {
    /// Opaque application frame suitable for both composited and uncomposited windows.
    pub fn shell(self) -> Div {
        row()
            .size_full()
            .overflow_hidden()
            .text_color(self.text())
            .text_size(self.fs(f32::from(metrics::FONT_LABEL)))
            .line_height(self.fs(20.))
            .bg(self.opaque_shell())
    }

    pub fn panel(self) -> Div {
        column()
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_hidden()
            .rounded(self.radius())
            .bg(self.surface())
            .border_1()
            .border_color(self.border())
    }

    pub fn card(self) -> Div {
        column()
            .bg(self.role("bg-container"))
            .border_1()
            .border_color(self.border())
            .rounded(self.s(f32::from(metrics::RADII_XL)))
            .overflow_hidden()
    }

    pub fn toolbar(self) -> Div {
        row()
            .flex_shrink_0()
            .h(self.s(f32::from(metrics::TITLEBAR_HEIGHT)))
            .gap(self.s(8.))
            .justify_between()
            .px(self.s(16.))
            .border_b_1()
            .border_color(self.border())
    }

    pub fn nav_item(
        self,
        id: impl Into<ElementId>,
        glyph: &str,
        label: impl Into<SharedString>,
        active: bool,
    ) -> Button {
        let label = label.into();
        self.button(id, Variant::Ghost, Size::Medium)
            .h(self.ctrl_h(34., f32::from(metrics::FONT_LABEL)))
            .px(self.s(10.))
            .gap(self.s(9.))
            .justify_start()
            .w_full()
            .rounded(self.s(f32::from(metrics::RADII_LG)))
            .accessibility_label(label.clone())
            .selected(active)
            .when(active, |b| b.bg(self.role("sidebar-active")))
            .child(icon(glyph).size(self.s(16.)))
            .child(label)
    }

    pub fn table_header(self) -> Div {
        row()
            .flex_shrink_0()
            .min_h(self.ctrl_h(
                f32::from(metrics::TABLE_HEADER),
                f32::from(metrics::FONT_CAPTION),
            ))
            .px(self.s(16.))
            .gap(self.s(12.))
            .bg(self.role("bg-layout"))
            .text_size(self.fs(f32::from(metrics::FONT_CAPTION)))
            .text_color(self.subtle())
    }

    pub fn table_row(self) -> Div {
        row()
            .flex_shrink_0()
            .min_h(self.ctrl_h(
                f32::from(metrics::TABLE_ROW),
                f32::from(metrics::FONT_LABEL),
            ))
            .px(self.s(16.))
            .gap(self.s(12.))
            .border_t_1()
            .border_color(self.border())
            .hover(move |el| el.bg(self.role("sidebar-hover")))
    }

    pub fn empty(
        self,
        glyph: &str,
        title: impl Into<SharedString>,
        help: impl Into<SharedString>,
    ) -> Div {
        column()
            .w_full()
            .py(self.s(42.))
            .items_center()
            .gap(self.s(8.))
            .child(icon(glyph).size(self.s(25.)).text_color(self.subtle()))
            .child(title.into())
            .child(div().text_color(self.subtle()).child(help.into()))
    }

    /// A data-driven 7-day activity grid, column first. Values above 5 saturate.
    pub fn activity(self, days: &[u8]) -> Div {
        let colors = [
            "usage-level-0",
            "usage-level-1",
            "usage-level-2",
            "usage-level-3",
            "usage-level-4",
            "usage-level-5",
        ]
        .map(|key| self.role(key));
        row()
            .items_start()
            .gap(px(3.))
            .children(days.chunks(7).map(|week| {
                column().gap(px(3.)).children(week.iter().map(|level| {
                    div()
                        .size(px(10.))
                        .rounded(px(2.))
                        .bg(colors[usize::from(*level).min(5)])
                }))
            }))
    }
}

impl QTheme {
    /// Preview another palette without installing it. The caller owns selection.
    pub fn theme_card(self, id: impl Into<ElementId>, palette: QTheme) -> Button {
        let active = palette.id() == self.id();
        let title = palette.source().label;
        self.button(id, Variant::Outline, Size::Medium)
            .h(px(108.))
            .flex_1()
            .min_w_0()
            .flex_col()
            .items_start()
            .gap(px(13.))
            .rounded(dp(metrics::RADII_XL))
            .bg(palette.surface())
            .text_color(palette.text())
            .accessibility_label(title)
            .selected(active)
            .when(active, |b| b.border_2().border_color(self.primary()))
            .hover(|b| b.bg(palette.surface()).border_color(palette.primary()))
            .active(|b| b.bg(palette.surface()).border_color(palette.primary()))
            .child(
                row()
                    .w_full()
                    .justify_between()
                    .child(title)
                    .when(active, |r| {
                        r.child(icon("check").text_color(palette.primary()))
                    }),
            )
            .child(
                row().gap(px(5.)).children(
                    [
                        "primary",
                        "success",
                        "warning",
                        "error",
                        "info",
                        "accent-purple",
                        "accent-teal",
                    ]
                    .map(|key| div().size(px(18.)).rounded(px(4.)).bg(palette.role(key))),
                ),
            )
    }
}
