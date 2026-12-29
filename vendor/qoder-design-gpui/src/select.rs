use crate::{QTheme, QThemeExt, Size, State, Tone, icon, row};
use gpui_kit::{
    AnyElement, App, ElementId, Entity, SharedString, Window,
    component::{
        searchable_list::{SearchableListDelegate, SearchableListItem},
        select::{Select, SelectState},
    },
    prelude::*,
};

impl QTheme {
    /// A single-choice field with native keyboard navigation and popup placement.
    /// Keep the state in the view and size the parent to the desired field width.
    /// Subscribe to `SelectEvent::Confirm` for committed changes.
    ///
    /// ```no_run
    /// use qoder_design_gpui::{
    ///     QThemeExt, SelectOption, Tone,
    ///     component::{IndexPath, select::SelectState},
    ///     gpui::{AppContext, Context, Entity, IntoElement, Render, Window},
    /// };
    ///
    /// struct Form {
    ///     priority: Entity<SelectState<Vec<SelectOption<u8>>>>,
    /// }
    ///
    /// impl Form {
    ///     fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
    ///         let choices = vec![
    ///             SelectOption::new(1, "Normal"),
    ///             SelectOption::new(2, "High").badge(Tone::Warning),
    ///         ];
    ///         let priority = cx.new(|cx| {
    ///             SelectState::new(choices, Some(IndexPath::new(0)), window, cx)
    ///         });
    ///         Self { priority }
    ///     }
    /// }
    ///
    /// impl Render for Form {
    ///     fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
    ///         cx.qoder().select("priority", &self.priority, "Priority")
    ///     }
    /// }
    /// ```
    pub fn select<D: SearchableListDelegate>(
        self,
        id: impl Into<ElementId>,
        state: &Entity<SelectState<D>>,
        label: impl Into<SharedString>,
    ) -> Select<D> {
        let style = self.source().input(Size::Medium, State::Idle);
        Select::new(state)
            .id(id)
            .accessibility_label(label)
            .icon(icon("chevron-down").size(self.s(15.)))
            .h(self.ctrl_h(f32::from(style.height), f32::from(style.font_size)))
            .px(self.s(f32::from(style.padding_x)))
            .py_0()
            .rounded(self.s(f32::from(style.radius)))
            .text_size(self.fs(f32::from(style.font_size)))
    }
}

/// A stable application value with a separate, searchable display label.
/// Plain strings and custom GPUI Kit list items also work with [`QTheme::select`].
#[derive(Clone, Debug)]
pub struct SelectOption<T> {
    value: T,
    label: SharedString,
    tone: Option<Tone>,
    disabled: bool,
}

impl<T> SelectOption<T> {
    pub fn new(value: T, label: impl Into<SharedString>) -> Self {
        Self {
            value,
            label: label.into(),
            tone: None,
            disabled: false,
        }
    }

    /// Show the label as a status badge in the field and the menu.
    pub fn badge(mut self, tone: Tone) -> Self {
        self.tone = Some(tone);
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }
}

impl<T: Clone + PartialEq> SearchableListItem for SelectOption<T> {
    type Value = T;

    fn value(&self) -> &T {
        &self.value
    }

    fn title(&self) -> SharedString {
        self.label.clone()
    }

    fn disabled(&self) -> bool {
        self.disabled
    }

    fn display_title(&self) -> Option<AnyElement> {
        self.tone
            .map(|tone| OptionBadge(self.label.clone(), tone, self.disabled).into_any_element())
    }

    fn render(&self, _: &mut Window, _: &mut App) -> impl IntoElement {
        self.display_title()
            .unwrap_or_else(|| self.title().into_any_element())
    }
}

// The trigger asks for its title without an App. Resolve colors at render time
// so a long-lived SelectState follows theme changes.
#[derive(gpui_kit::IntoElement)]
struct OptionBadge(SharedString, Tone, bool);

impl RenderOnce for OptionBadge {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        row()
            .when(self.2, |el| el.opacity(0.5))
            .child(cx.qoder().badge(self.0, self.1))
    }
}
