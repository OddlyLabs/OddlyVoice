//! OddlyVoice 工作台。悬浮栏切换空间，侧栏展示当前空间的页面。
//! 设置关闭后恢复进入设置前的页面。
mod about_dialog;
mod chrome;
mod editor;
mod intelligence;
mod navigation;
mod pages;

use super::{
    AppHub, AsyncStatus, HubChanged, ImportDestination, ImportStatus, login_required_badge, motion,
    pick::format_rel_time, render_provider_icon, status_dot,
};
use crate::controller::{HudKind, Msg, RowState};
use crate::settings::{
    DockAppearance, MULTI_CHANNEL, PickDockEdge, PickMode, REPO_URL, Settings, ThemeFamily,
    find_plugin, provider_icon, provider_needs_login, provider_title,
};
use crate::updater::{self, UpdateState};
#[cfg(feature = "screenshots")]
use gpui_kit::TestSupportExt as _;
use gpui_kit::{
    App, Div, Entity, FocusHandle, FontWeight, Hsla, ScrollAnchor, ScrollHandle, Subscription,
    Window, WindowControlArea,
    component::{
        button::{Button as MenuButton, ButtonVariants},
        input::{InputEvent, InputState, TextareaState},
        menu::{DropdownMenu, PopupMenuItem},
    },
    div, hsla, img, linear_color_stop, linear_gradient, point,
    prelude::*,
    px,
};
use intelligence::Fields;
use motion::Transition;
use navigation::{Navigation, PLUGIN_PAGES, Page, Page::*, SETTINGS_GROUPS, Space};
use oddly_core::plugin::{ConfigFieldType, InstalledPlugin};
use qoder_design_gpui::{
    QTheme, QThemeExt, Size, SwitchSize, Tone, Variant, column, icon, metrics, row,
};
use std::collections::{BTreeMap, BTreeSet};

const DOCK_INSET: f32 = 8.;
const DOCK_TOP_INSET: f32 = metrics::TITLEBAR_HEIGHT as f32 + 6.;
const DOCK_BOTTOM_INSET: f32 = 8.;
const SIDEBAR_DOCK_CLEARANCE: f32 = DOCK_INSET + metrics::DOCK_WIDTH as f32 + 6.;
const CONTENT_DOCK_CLEARANCE: f32 = 60.;
const SETTINGS_CONTENT_MAX_W: f32 = 820.;
const WORKBENCH_CONTENT_MAX_W: f32 = 884.;
const EXPANDED_WIDTH: f32 = 940.;
#[cfg(feature = "screenshots")]
pub(crate) const ABOUT_SCROLL_ID: (&str, usize) = ("panel-scroll", About as usize);
#[cfg(feature = "screenshots")]
pub(crate) const INSTALLED_SCROLL_ID: (&str, usize) = ("panel-scroll", InstalledPlugins as usize);
#[cfg(feature = "screenshots")]
pub(crate) const APPEARANCE_SCROLL_ID: (&str, usize) = ("panel-scroll", Appearance as usize);

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub(super) enum HistoryFilter {
    #[default]
    All,
    Delivery(crate::history::Delivery),
    Provider(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum ConfirmAction {
    NewDraft,
    ClearHistory,
    ClearVocabulary,
    UninstallPlugin(String),
    UninstallPlugins(Vec<(String, String)>),
}

struct Sidebar {
    expanded: bool,
    medium: bool,
}
impl Default for Sidebar {
    fn default() -> Self {
        Self {
            expanded: true,
            medium: false,
        }
    }
}
impl Sidebar {
    fn visible(&self, logical_width: f32) -> bool {
        if logical_width >= EXPANDED_WIDTH {
            self.expanded
        } else {
            self.medium
        }
    }
    fn toggle(&mut self, logical_width: f32) {
        let visible = if logical_width >= EXPANDED_WIDTH {
            &mut self.expanded
        } else {
            &mut self.medium
        };
        *visible = !*visible;
    }
}

pub struct SettingsView {
    hub: Entity<AppHub>,
    window_visible: bool,
    logo_frame: crate::assets::BlinkFrame,
    blink_task: Option<gpui_kit::Task<()>>,
    about_dialog: Option<about_dialog::AboutDialog>,
    navigation: Navigation,
    history_filter: HistoryFilter,
    sidebar: Sidebar,
    sidebar_toggle: FocusHandle,
    draft: Entity<TextareaState>,
    query: Entity<InputState>,
    vocabulary_input: Entity<InputState>,
    plugin_url_input: Entity<InputState>,
    plugin_endpoint_input: Entity<InputState>,
    editing_plugin: Option<String>,
    plugin_field_inputs: BTreeMap<String, Entity<InputState>>,
    installed_scroll: ScrollHandle,
    editing_anchor: ScrollAnchor,
    uninstall_anchor: ScrollAnchor,
    plugin_row_anchor: ScrollAnchor,
    revealed_plugin: Option<String>,
    import_scroll: ScrollHandle,
    source_anchor: ScrollAnchor,
    revealed_source: Option<String>,
    system_speech_langs: Vec<oddly_core::system_speech::SystemSpeechLanguage>,
    selected_index_plugins: BTreeMap<String, BTreeSet<String>>,
    selected_installed_plugins: BTreeSet<String>,
    show_import_json: bool,
    pending_import_key: Option<(String, String)>,
    fields: Fields,
    meter: bool,
    confirm: Option<ConfirmAction>,
    notice: Option<String>,
    notice_id: u64,
    notice_closing: bool,
    last_hub_notice_seq: u64,
    page_anim_start: std::time::Instant,
    notice_anim_start: std::time::Instant,
    notice_exit_start: std::time::Instant,
    sidebar_anim: Transition,
    sidebar_target: bool,
    dock_joined_visual: bool,
    dock_morph: Transition,
    dock_space: Transition,
    dock_vis: Transition,
    drawer_anim_start: std::time::Instant,
    review_anim_start: std::time::Instant,
    last_theme_key: (String, ThemeFamily),
    last_shell_bg: Hsla,
    theme_fade_color: Option<Hsla>,
    theme_fade_start: std::time::Instant,
    _keystroke_sub: Subscription,
}

impl SettingsView {
    pub fn new(hub: Entity<AppHub>, w: &mut Window, cx: &mut Context<Self>) -> Self {
        let draft = cx.new(|cx| {
            TextareaState::new(w, cx)
                .placeholder("在这里输入文字，或点击下方麦克风开始听写…")
                .rows(4)
        });
        let query = cx.new(|cx| InputState::new(w, cx).placeholder("搜索内容或渠道"));
        let vocabulary_input =
            cx.new(|cx| InputState::new(w, cx).placeholder("例如 OddlyVoice 或星桥"));
        cx.subscribe_in(
            &vocabulary_input,
            w,
            |this, _, event: &InputEvent, w, cx| match event {
                InputEvent::Change => cx.notify(),
                InputEvent::PressEnter {
                    secondary: false,
                    shift: false,
                } => this.add_vocabulary_term(w, cx),
                _ => {}
            },
        )
        .detach();
        cx.subscribe(&query, |_, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        })
        .detach();
        cx.subscribe(&draft, |this, draft, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                let nonempty = !draft.read(cx).value().is_empty();
                this.hub.update(cx, |hub, _| hub.draft_nonempty = nonempty);
                this.confirm = None;
                cx.notify();
            }
        })
        .detach();
        let (settings, initial_notice_seq, initial_pending_key) = {
            let h = hub.read(cx);
            (
                h.snapshot_settings.clone(),
                h.notice_seq,
                h.pending_import
                    .as_ref()
                    .map(|p| (p.manifest.id.clone(), p.sha256.clone())),
            )
        };
        let initial_dock_joined = settings.dock_joined;
        let initial_theme_key = (settings.theme.clone(), settings.theme_family);
        let ui = cx.qoder();
        let initial_shell_bg = ui.opaque_shell();
        let sidebar = Sidebar::default();
        let sidebar_target = sidebar.visible(Self::logical_width(w, ui));
        let plugin_url_input =
            cx.new(|cx| InputState::new(w, cx).placeholder("粘贴 HTTPS 链接或本地路径"));
        cx.subscribe(
            &plugin_url_input,
            |this, _, event: &InputEvent, cx| match event {
                InputEvent::Change => cx.notify(),
                InputEvent::PressEnter {
                    secondary: false,
                    shift: false,
                } => this.submit_plugin_url(cx),
                _ => {}
            },
        )
        .detach();
        let plugin_endpoint_input = cx.new(|cx| {
            InputState::new(w, cx).placeholder("https://example.com/v1/audio/transcriptions")
        });
        cx.subscribe(
            &plugin_endpoint_input,
            |this, _, event: &InputEvent, cx| match event {
                InputEvent::Change => cx.notify(),
                InputEvent::PressEnter {
                    secondary: false,
                    shift: false,
                } => this.submit_plugin_endpoint(cx),
                _ => {}
            },
        )
        .detach();
        let fields = Fields::new(&settings, w, cx);

        // 全局拦截当前主窗口的 Ctrl+/Ctrl-/Ctrl+0 缩放热键（无论焦点位于输入框还是空白处均生效）
        let my_window = w.window_handle();
        let weak_self = cx.weak_entity();
        let keystroke_sub = cx.intercept_keystrokes(move |ev, window, cx| {
            if window.window_handle() != my_window {
                return;
            }
            let mods = ev.keystroke.modifiers;
            if mods.secondary(cx) && !mods.alt {
                let delta = match ev.keystroke.key.as_str() {
                    "=" | "+" => Some(5i16),
                    "-" | "_" => Some(-5i16),
                    "0" => Some(0i16),
                    _ => None,
                };
                if let Some(d) = delta {
                    let _ = weak_self.update(cx, |v, cx| {
                        if d == 0 {
                            v.reset_ui_scale(cx);
                        } else {
                            v.adjust_ui_scale(d, cx);
                        }
                    });
                    cx.stop_propagation();
                }
            }
        });

        cx.subscribe_in(&hub, w, |this, hub, event, _, cx| {
            match event {
                HubChanged::Level
                    if !this.window_visible
                        || (!this.meter
                            && !hub.read(cx).draft_active
                            && this.page() != Compare) => {}
                HubChanged::Pick | HubChanged::Hud
                    if !this.window_visible || this.page() != Draft => {}
                HubChanged::Timing if !this.window_visible || this.page() != About => {}
                HubChanged::Compare if !this.window_visible || this.page() != Compare => {}
                HubChanged::Settings => {
                    let (s, notice_seq, notice_msg) = {
                        let h = hub.read(cx);
                        (
                            h.snapshot_settings.clone(),
                            h.notice_seq,
                            h.notice_msg.clone(),
                        )
                    };
                    if notice_seq != this.last_hub_notice_seq {
                        this.last_hub_notice_seq = notice_seq;
                        if let Some(msg) = notice_msg {
                            this.toast(msg, cx);
                        }
                    }
                    if s.dock_joined != this.dock_joined_visual {
                        let reduce = cx.reduce_motion() || !this.window_visible;
                        this.dock_joined_visual = s.dock_joined;
                        let target = if s.dock_joined { 1.0 } else { 0.0 };
                        this.dock_morph
                            .animate_to(target, motion::ease_emphasized, reduce);
                    }
                    let next_theme_key = (s.theme.clone(), s.theme_family);
                    if next_theme_key != this.last_theme_key {
                        this.last_theme_key = next_theme_key;
                        if this.window_visible && !cx.reduce_motion() {
                            this.theme_fade_color = Some(this.last_shell_bg);
                            this.theme_fade_start = std::time::Instant::now();
                        }
                        this.last_shell_bg = cx.qoder().opaque_shell();
                    }
                    if this.window_visible {
                        cx.notify();
                    }
                }
                HubChanged::Plugins => {
                    let existing: BTreeSet<_> = hub
                        .read(cx)
                        .plugins
                        .iter()
                        .filter(|plugin| !plugin.builtin)
                        .map(|plugin| plugin.manifest.id.clone())
                        .collect();
                    this.selected_installed_plugins
                        .retain(|id| existing.contains(id));
                    // 按插件 ID 和清单哈希区分不同的安装预览。
                    let next_key = hub
                        .read(cx)
                        .pending_import
                        .as_ref()
                        .map(|p| (p.manifest.id.clone(), p.sha256.clone()));
                    if next_key != this.pending_import_key {
                        this.show_import_json = false;
                        if next_key.is_some() {
                            this.review_anim_start = std::time::Instant::now();
                            this.reset_import_scroll();
                        }
                        if this.page().space().is_some()
                            && this.page() != AddPlugins
                            && next_key.is_some()
                        {
                            this.toast("有插件等待安装确认，可在「添加插件」中继续", cx);
                        }
                        this.pending_import_key = next_key;
                    }
                    if this
                        .editing_plugin
                        .as_ref()
                        .is_some_and(|id| find_plugin(&hub.read(cx).plugins, id).is_none())
                    {
                        this.close_plugin_config(cx);
                    }
                    if this.window_visible {
                        cx.notify();
                    }
                }
                _ => {
                    if this.window_visible {
                        cx.notify();
                    }
                }
            }
        })
        .detach();
        cx.observe_window_appearance(w, |this, _, cx| {
            let s = this.hub.read(cx).snapshot_settings.clone();
            if s.theme == "system" {
                let prev_bg = this.last_shell_bg;
                super::apply_theme(
                    "system",
                    s.theme_family,
                    s.ui_scale,
                    s.font_size,
                    &s.font_family,
                    cx,
                );
                if this.window_visible && !cx.reduce_motion() {
                    this.theme_fade_color = Some(prev_bg);
                    this.theme_fade_start = std::time::Instant::now();
                }
                this.last_shell_bg = cx.qoder().opaque_shell();
                if this.window_visible {
                    cx.notify();
                }
            }
        })
        .detach();
        let settled = std::time::Instant::now() - std::time::Duration::from_secs(2);
        let installed_scroll = ScrollHandle::new();
        let import_scroll = ScrollHandle::new();
        Self {
            hub,
            window_visible: true,
            logo_frame: Default::default(),
            blink_task: None,
            about_dialog: None,
            navigation: Navigation::default(),
            history_filter: HistoryFilter::All,
            sidebar,
            sidebar_toggle: cx.focus_handle(),
            draft,
            query,
            vocabulary_input,
            plugin_url_input,
            plugin_endpoint_input,
            editing_plugin: None,
            plugin_field_inputs: BTreeMap::new(),
            editing_anchor: ScrollAnchor::for_handle(installed_scroll.clone()),
            uninstall_anchor: ScrollAnchor::for_handle(installed_scroll.clone()),
            plugin_row_anchor: ScrollAnchor::for_handle(installed_scroll.clone()),
            revealed_plugin: None,
            installed_scroll,
            source_anchor: ScrollAnchor::for_handle(import_scroll.clone()),
            import_scroll,
            revealed_source: None,
            system_speech_langs: Vec::new(),
            selected_index_plugins: BTreeMap::new(),
            selected_installed_plugins: BTreeSet::new(),
            show_import_json: false,
            pending_import_key: initial_pending_key,
            fields,
            meter: false,
            confirm: None,
            notice: None,
            notice_id: 0,
            notice_closing: false,
            last_hub_notice_seq: initial_notice_seq,
            page_anim_start: settled,
            notice_anim_start: settled,
            notice_exit_start: settled,
            sidebar_anim: Transition::settled(
                if sidebar_target { 1.0 } else { 0.0 },
                motion::DURATION_LAYOUT_MS,
            ),
            sidebar_target,
            dock_joined_visual: initial_dock_joined,
            dock_morph: Transition::settled(
                if initial_dock_joined { 1.0 } else { 0.0 },
                motion::DURATION_BASE_MS,
            ),
            dock_space: Transition::settled(
                Space::Workbench.slot_index(),
                motion::DURATION_FAST_MS,
            ),
            dock_vis: Transition::settled(1.0, motion::DURATION_BASE_MS),
            drawer_anim_start: settled,
            review_anim_start: settled,
            last_theme_key: initial_theme_key,
            last_shell_bg: initial_shell_bg,
            theme_fade_color: None,
            theme_fade_start: settled,
            _keystroke_sub: keystroke_sub,
        }
    }

    pub fn set_window_visible(&mut self, visible: bool) {
        self.window_visible = visible;
        if !visible {
            self.blink_task = None;
            self.logo_frame = Default::default();
        }
    }

    fn sync_logo_motion(&mut self, cx: &mut Context<Self>) {
        if !self.window_visible || cx.reduce_motion() {
            self.blink_task = None;
            self.logo_frame = Default::default();
        } else if self.blink_task.is_none() {
            // 三处 Logo 共用一个计时器。睁眼静止时无需连续重绘整个窗口。
            self.blink_task = Some(cx.spawn(async move |view, cx| {
                let frames = crate::assets::BlinkFrame::CYCLE;
                let mut delay = frames[0].1;
                for (frame, duration) in frames.into_iter().cycle().skip(1) {
                    cx.background_executor()
                        .timer(std::time::Duration::from_millis(delay))
                        .await;
                    delay = duration;
                    if view
                        .update(cx, |v, cx| {
                            v.logo_frame = frame;
                            cx.notify();
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            }));
        }
    }

    fn close_plugin_config(&mut self, cx: &mut Context<Self>) {
        if let Some(id) = self.editing_plugin.take() {
            self.hub.update(cx, |h, _| h.invalidate_plugin_test(&id));
        }
        self.plugin_field_inputs.clear();
        cx.notify();
    }

    fn plugin_config_changed(&self, cx: &App) -> bool {
        let hub = self.hub.read(cx);
        let Some(p) = self
            .editing_plugin
            .as_ref()
            .and_then(|id| find_plugin(&hub.plugins, id))
        else {
            return false;
        };
        let stored = hub.snapshot_settings.plugin_configs.get(&p.manifest.id);
        p.manifest.config_schema.iter().any(|field| {
            self.plugin_field_inputs
                .get(&field.key)
                .is_some_and(|input| {
                    input.read(cx).value().trim()
                        != stored
                            .and_then(|cfg| cfg.get(&field.key))
                            .unwrap_or(&field.default)
                            .trim()
                })
        })
    }

    fn toggle_plugin_config(&mut self, plugin_id: String, w: &mut Window, cx: &mut Context<Self>) {
        if self.editing_plugin.as_deref() == Some(plugin_id.as_str()) {
            if self.plugin_config_changed(cx) {
                Self::reveal_after_layout(self.editing_anchor.clone(), w);
                self.toast("请保存配置，或取消更改后关闭", cx);
            } else {
                self.close_plugin_config(cx);
                self.locate_plugin(plugin_id, w, cx);
            }
        } else {
            self.open_plugin_config(plugin_id, w, cx);
        }
    }

    fn reveal_after_layout(anchor: ScrollAnchor, w: &mut Window) {
        // The first frame lays out the target. The following frame applies the scroll offset.
        w.on_next_frame(move |w, cx| {
            anchor.scroll_to(w, cx);
            w.on_next_frame(|w, _| w.refresh());
        });
        w.refresh();
    }

    fn locate_plugin(&mut self, id: String, w: &mut Window, cx: &mut Context<Self>) {
        self.go(InstalledPlugins, cx);
        if self.page() == InstalledPlugins && find_plugin(&self.hub.read(cx).plugins, &id).is_some()
        {
            self.revealed_plugin = Some(id);
            Self::reveal_after_layout(self.plugin_row_anchor.clone(), w);
            cx.notify();
        }
    }

    fn open_plugin_config(&mut self, plugin_id: String, w: &mut Window, cx: &mut Context<Self>) {
        self.go(InstalledPlugins, cx);
        if self.page() != InstalledPlugins {
            return;
        }
        if self.confirm.take().is_some() {
            cx.notify();
        }
        if self.editing_plugin.as_deref() == Some(plugin_id.as_str()) {
            Self::reveal_after_layout(self.editing_anchor.clone(), w);
            cx.notify();
            return;
        }
        let (schema, existing, is_system_speech) = {
            let hub = self.hub.read(cx);
            let Some(plugin) = find_plugin(&hub.plugins, &plugin_id) else {
                return;
            };
            let schema = plugin.manifest.config_schema.clone();
            let existing = hub.snapshot_settings.provider_config(&plugin_id);
            let is_system_speech = matches!(
                plugin.manifest.transport,
                oddly_core::plugin::TransportSpec::SystemSpeech { .. }
            );
            (schema, existing, is_system_speech)
        };
        if self.plugin_config_changed(cx) {
            Self::reveal_after_layout(self.editing_anchor.clone(), w);
            self.toast("请先保存或取消当前插件的更改", cx);
            return;
        }
        if is_system_speech && self.system_speech_langs.is_empty() {
            self.system_speech_langs = oddly_core::system_speech::installed_languages();
        }
        self.close_plugin_config(cx);
        for f in schema {
            let val = existing
                .get(&f.key)
                .cloned()
                .unwrap_or_else(|| f.default.clone());
            let ph = f.placeholder.clone();
            let masked = f.field_type == ConfigFieldType::Secret;
            let input = cx.new(|cx| {
                let mut st = InputState::new(w, cx).default_value(val);
                if !ph.is_empty() {
                    st = st.placeholder(ph);
                }
                if masked {
                    st = st.masked(true);
                }
                st
            });
            cx.subscribe(&input, |v, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    if let Some(id) = &v.editing_plugin {
                        v.hub.update(cx, |h, _| h.invalidate_plugin_test(id));
                    }
                    cx.notify();
                }
            })
            .detach();
            self.plugin_field_inputs.insert(f.key, input);
        }
        self.editing_plugin = Some(plugin_id);
        self.revealed_plugin = None;
        self.drawer_anim_start = std::time::Instant::now();
        Self::reveal_after_layout(self.editing_anchor.clone(), w);
        cx.notify();
    }

    pub(super) fn collect_plugin_config(&self, cx: &App) -> BTreeMap<String, String> {
        let mut vals = BTreeMap::new();
        for (k, ent) in &self.plugin_field_inputs {
            vals.insert(k.clone(), ent.read(cx).value().trim().to_string());
        }
        vals
    }

    pub(super) fn save_plugin_config(&mut self, plugin_id: String, cx: &mut Context<Self>) {
        let vals = self.collect_plugin_config(cx);
        if let Some(plugin) = find_plugin(&self.hub.read(cx).plugins, &plugin_id) {
            if let Some(reason) = plugin.manifest.missing_required_field(&vals) {
                self.toast(reason, cx);
                return;
            }
        } else {
            return;
        }
        oddly_core::plugin::evict_plugin_runtime(&plugin_id);
        self.update(cx, move |s| {
            s.plugin_configs.insert(plugin_id, vals);
        });
        self.toast("插件配置已应用，正在保存", cx);
    }

    pub(super) fn refresh_system_speech_langs(&mut self, cx: &mut Context<Self>) {
        self.system_speech_langs = oddly_core::system_speech::installed_languages();
        self.toast(
            format!(
                "已刷新系统语音包（检测到 {} 种语言）",
                self.system_speech_langs.len()
            ),
            cx,
        );
    }

    fn set_system_speech_language(&mut self, tag: String, w: &mut Window, cx: &mut Context<Self>) {
        if let Some(ent) = self.plugin_field_inputs.get("language") {
            ent.update(cx, |st, cx| st.set_value(tag, w, cx));
            cx.notify();
        }
    }

    pub(super) fn sidebar_openness(&self, reduce_motion: bool) -> f32 {
        self.sidebar_anim.value(motion::ease_out, reduce_motion)
    }

    pub(super) fn dock_join_progress(&self, reduce_motion: bool) -> f32 {
        self.dock_morph
            .value(motion::ease_emphasized, reduce_motion)
    }

    pub(super) fn dock_space_slot(&self, reduce_motion: bool) -> f32 {
        self.dock_space
            .value(motion::ease_emphasized, reduce_motion)
    }

    pub(super) fn drawer_ease(&self, reduce_motion: bool) -> f32 {
        motion::ease_emphasized(motion::progress(
            self.drawer_anim_start,
            motion::DURATION_LAYOUT_MS,
            reduce_motion,
        ))
    }

    pub(super) fn review_ease(&self, reduce_motion: bool) -> f32 {
        motion::ease_emphasized(motion::progress(
            self.review_anim_start,
            motion::DURATION_BASE_MS,
            reduce_motion,
        ))
    }

    pub(super) fn dock_visibility(&self, reduce_motion: bool) -> f32 {
        self.dock_vis.value(motion::ease_emphasized, reduce_motion)
    }

    fn toggle_sidebar(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.sidebar.toggle(Self::logical_width(w, cx.qoder()));
        self.sidebar_toggle.focus(w, cx);
        cx.notify();
    }

    fn logical_width(w: &Window, ui: QTheme) -> f32 {
        f32::from(w.viewport_size().width) / ui.ui_scale()
    }

    fn sidebar_width(w: &Window, ui: QTheme) -> f32 {
        let vw = f32::from(w.viewport_size().width);
        let base = if vw < 860. {
            196.
        } else if vw < 1100. {
            218.
        } else {
            236.
        };
        (base * ui.ui_scale()).min((vw * 0.34).max(180.))
    }

    pub fn suspend(&mut self, cx: &mut Context<Self>) {
        let was_meter = self.meter;
        self.meter = false;
        self.hub.update(cx, |hub, cx| {
            if hub.recording_mode.is_some() {
                hub.stop_record_shortcut(cx);
            }
            if was_meter {
                let _ = hub.tx.send(Msg::Meter(false));
            }
            if hub.compare.active {
                let _ = hub.tx.send(Msg::CompareStop);
            }
            if hub.draft_active {
                let _ = hub.tx.send(Msg::DraftCancel);
            }
        });
        cx.notify();
    }

    pub fn insert_text(&mut self, text: String, w: &mut Window, cx: &mut Context<Self>) {
        self.draft.update(cx, |d, cx| d.insert(text, w, cx));
        self.confirm = None;
        cx.notify();
    }

    fn page(&self) -> Page {
        self.navigation.page()
    }

    fn submit_plugin_url(&mut self, cx: &mut Context<Self>) {
        if self.page() != AddPlugins {
            return;
        }
        let input = self.plugin_url_input.read(cx);
        if input.is_composing() {
            return;
        }
        let url = input.value().trim().to_owned();
        if !url.is_empty() {
            self.begin_plugin_import(cx, |h, cx| h.import_smart_url(url, cx));
        }
    }

    fn submit_plugin_endpoint(&mut self, cx: &mut Context<Self>) {
        if self.page() != AddPlugins {
            return;
        }
        let input = self.plugin_endpoint_input.read(cx);
        if input.is_composing() {
            return;
        }
        let url = input.value().trim().to_owned();
        if !url.is_empty() {
            self.begin_plugin_import(cx, |h, cx| h.preview_plugin_endpoint(&url, cx));
        }
    }

    fn begin_plugin_import(
        &mut self,
        cx: &mut Context<Self>,
        start: impl FnOnce(&mut AppHub, &mut Context<AppHub>),
    ) {
        if !self.hub.read(cx).import_blocked() {
            self.reset_import_scroll();
            self.hub.update(cx, start);
        } else {
            self.toast("请先完成当前的插件操作", cx);
        }
    }

    fn drop_plugin_paths(&mut self, paths: &gpui_kit::ExternalPaths, cx: &mut Context<Self>) {
        if paths.paths().is_empty() {
            return;
        }
        self.go(AddPlugins, cx);
        let paths = paths.paths().to_vec();
        self.begin_plugin_import(cx, |hub, cx| hub.import_local_paths(paths, cx));
    }

    fn reset_import_scroll(&mut self) {
        self.revealed_source = None;
        self.import_scroll.set_offset(point(px(0.), px(0.)));
    }

    fn follow_import_destination(
        &mut self,
        target: ImportDestination,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match target {
            ImportDestination::Installed(Some(id)) => self.open_plugin_config(id, w, cx),
            ImportDestination::Installed(None) => {
                self.installed_scroll.set_offset(point(px(0.), px(0.)));
                self.go(InstalledPlugins, cx);
            }
            ImportDestination::Source(url) => {
                self.revealed_source = Some(url);
                Self::reveal_after_layout(self.source_anchor.clone(), w);
                cx.notify();
            }
        }
    }

    fn use_channel(&mut self, id: String, cx: &mut Context<Self>) {
        let hub = self.hub.read(cx);
        if hub.draft_active || hub.compare.active || hub.snapshot_settings.channel == id {
            return;
        }
        let Some(plugin) = find_plugin(&hub.plugins, &id) else {
            return;
        };
        if hub
            .snapshot_settings
            .plugin_unavailable_reason(plugin)
            .is_none()
        {
            self.update(cx, |s| s.channel = id);
        }
    }

    fn set_multi_channel(&mut self, enabled: bool, cx: &mut Context<Self>) {
        let hub = self.hub.read(cx);
        let settings = &hub.snapshot_settings;
        if enabled == settings.is_multi() || hub.draft_active || hub.compare.active {
            return;
        }
        let ready: Vec<String> = hub
            .plugins
            .iter()
            .filter(|p| settings.plugin_unavailable_reason(p).is_none())
            .map(|p| p.manifest.id.clone())
            .collect();
        if enabled {
            if ready.len() < 2 {
                self.toast("同时识别需要至少两个可用插件", cx);
                return;
            }
            self.update(cx, |s| {
                // 尽量保留用户上次选择的组合，只有可用渠道不足两个时才补齐。
                if s.multi.iter().filter(|id| ready.contains(id)).count() < 2 {
                    s.multi.retain(|id| ready.contains(id));
                    for id in std::iter::once(&s.channel).chain(&ready) {
                        if ready.contains(id) && !s.multi.contains(id) {
                            s.multi.push(id.clone());
                        }
                        if s.multi.len() >= 2 {
                            break;
                        }
                    }
                }
                s.channel = MULTI_CHANNEL.into();
            });
        } else if let Some(id) = settings
            .multi
            .iter()
            .find(|id| ready.contains(id))
            .cloned()
            .or_else(|| ready.first().cloned())
            .or_else(|| hub.plugins.first().map(|p| p.manifest.id.clone()))
        {
            self.update(cx, |s| s.channel = id);
        }
    }

    fn can_leave_page(&mut self, cx: &mut Context<Self>) -> bool {
        let hub = self.hub.read(cx);
        let hint = match self.page() {
            Draft if hub.draft_active => "请先结束或取消当前听写",
            Compare if hub.compare.active => "请先结束或取消当前对比",
            _ => return true,
        };
        self.toast(hint, cx);
        false
    }

    fn go(&mut self, page: Page, cx: &mut Context<Self>) {
        if page != self.page()
            && self.can_leave_page(cx)
            && let Some(previous) = self.navigation.visit(page)
        {
            self.show(previous, cx);
        }
    }

    fn activate_space(&mut self, space: Space, cx: &mut Context<Self>) {
        self.go(self.navigation.space_page(space), cx);
    }

    fn open_settings(&mut self, cx: &mut Context<Self>) {
        self.go(self.navigation.settings_page(), cx);
    }

    fn leave_settings(&mut self, cx: &mut Context<Self>) {
        if let Some(previous) = self.navigation.close_settings() {
            self.show(previous, cx);
        }
    }

    fn settings_return_label(&self) -> &'static str {
        match self.navigation.settings_return_page().space() {
            Some(Space::Engines) => "返回插件管理",
            Some(Space::History) => "返回历史记录",
            _ => "返回工作台",
        }
    }

    fn show(&mut self, previous: Page, cx: &mut Context<Self>) {
        let space = self.page().space();
        let prev_space = previous.space();
        if self.meter || self.hub.read(cx).recording_mode.is_some() {
            self.suspend(cx);
        }
        if self.page() == General {
            self.hub.update(cx, |hub, _| {
                hub.refresh_autostart();
                hub.refresh_shortcuts();
            });
        }
        let reduce = cx.reduce_motion();
        if let Some(next_space) = space {
            let next_slot = next_space.slot_index();
            if prev_space.is_some() {
                self.dock_space
                    .animate_to(next_slot, motion::ease_emphasized, reduce);
            } else {
                self.dock_space.snap(next_slot);
            }
        }
        if prev_space.is_some() != space.is_some() {
            let target = if space.is_some() { 1.0 } else { 0.0 };
            self.dock_vis
                .animate_to(target, motion::ease_emphasized, reduce);
        }
        self.page_anim_start = std::time::Instant::now();
        self.revealed_plugin = None;
        if self.page() == AddPlugins && self.hub.read(cx).pending_import.is_some() {
            self.reset_import_scroll();
        }
        self.confirm = None;
        if self.notice.take().is_some() {
            self.notice_id = self.notice_id.wrapping_add(1);
        }
        self.notice_closing = false;
        cx.notify();
    }

    fn navigate(&mut self, forward: bool, cx: &mut Context<Self>) {
        if self.navigation.history_page(forward).is_some()
            && self.can_leave_page(cx)
            && let Some(previous) = self.navigation.step(forward)
        {
            self.show(previous, cx);
        }
    }

    pub(super) fn toast(&mut self, msg: impl Into<String>, cx: &mut Context<Self>) {
        self.notice = Some(msg.into());
        self.notice_closing = false;
        self.notice_id = self.notice_id.wrapping_add(1);
        self.notice_anim_start = std::time::Instant::now();
        let id = self.notice_id;
        cx.notify();
        cx.spawn(async move |view, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_secs(2))
                .await;
            let start_fade = view
                .update(cx, |v, cx| {
                    if v.notice_id != id {
                        return false;
                    }
                    if cx.reduce_motion() {
                        v.notice = None;
                        v.notice_closing = false;
                        cx.notify();
                        return false;
                    }
                    v.notice_closing = true;
                    v.notice_exit_start = std::time::Instant::now();
                    cx.notify();
                    true
                })
                .unwrap_or(false);
            if start_fade {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(180))
                    .await;
                let _ = view.update(cx, |v, cx| {
                    if v.notice_id == id {
                        v.notice = None;
                        v.notice_closing = false;
                        cx.notify();
                    }
                });
            }
        })
        .detach();
    }

    pub(super) fn copy(&mut self, text: String, cx: &mut Context<Self>) {
        if text.trim().is_empty() {
            self.toast("还没有可复制的内容", cx);
            return;
        }
        cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(text));
        self.toast("已复制到剪贴板", cx);
    }

    pub(super) fn update(&self, cx: &mut App, f: impl FnOnce(&mut Settings)) {
        self.hub.update(cx, |h, cx| h.update_settings(cx, f));
    }

    fn toggle_theme(&self, cx: &mut App) {
        let dark = cx.qoder().is_dark();
        self.update(cx, |s| s.theme = if dark { "light" } else { "dark" }.into());
    }

    pub(super) fn adjust_ui_scale(&mut self, delta: i16, cx: &mut Context<Self>) {
        let cur = self.hub.read(cx).snapshot_settings.ui_scale as i16;
        let next = (cur + delta).clamp(80, 150) as u8;
        if next as i16 != cur {
            self.update(cx, |s| s.ui_scale = next);
        }
        self.toast(format!("界面缩放 {next}%"), cx);
    }

    pub(super) fn reset_ui_scale(&mut self, cx: &mut Context<Self>) {
        self.update(cx, |s| s.ui_scale = 100);
        self.toast("界面缩放已重置为 100%", cx);
    }

    pub(super) fn adjust_font_size(&mut self, delta: i16, cx: &mut Context<Self>) {
        let cur = self.hub.read(cx).snapshot_settings.font_size as i16;
        let next = (cur + delta).clamp(11, 20) as u8;
        if next as i16 != cur {
            self.update(cx, |s| s.font_size = next);
        }
        self.toast(format!("字体大小 {next}px"), cx);
    }

    pub(super) fn send(&self, msg: Msg, cx: &App) {
        let _ = self.hub.read(cx).tx.send(msg);
    }

    fn open_search(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.go(History, cx);
        if self.page() != History {
            return;
        }
        let query = self.query.clone();
        cx.on_next_frame(w, move |_, w, cx| query.update(cx, |s, cx| s.focus(w, cx)));
    }

    fn panel(
        &self,
        ui: QTheme,
        available_w: f32,
        content_inset: f32,
        sidebar_visible: bool,
        w: &Window,
        cx: &Context<Self>,
    ) -> Div {
        let hub = self.hub.read(cx);
        let page = self.page();
        let (glyph, title) = page.info();
        let head = row()
            .px(ui.s(18.))
            .gap(ui.s(8.))
            .h(ui.ctrl_h(48., 14.))
            .flex_shrink_0()
            .child(icon(glyph).size(ui.s(16.)).text_color(ui.subtle()))
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .font_weight(FontWeight::MEDIUM)
                    .child(title),
            )
            .child(div().flex_1())
            .when(self.page() == Draft, |h| {
                h.when(!hub.draft_recovery.is_empty(), |h| {
                    h.child(
                        ui.button("draft-recover", Variant::Secondary, Size::Medium)
                            .child(format!("取回 {} 条", hub.draft_recovery.len()))
                            .on_click(cx.listener(|v, _, w, cx| {
                                let text = v.hub.read(cx).draft_recovery.join("\n");
                                v.insert_text(text, w, cx);
                                v.hub.update(cx, |h, _| h.draft_recovery.clear());
                                cx.notify();
                            })),
                    )
                    .child(
                        ui.icon_button("draft-forget", "trash", "清除未插入的临时文字")
                            .on_click(cx.listener(|v, _, _, cx| {
                                v.hub.update(cx, |h, _| h.draft_recovery.clear());
                                cx.notify();
                            })),
                    )
                })
                .child(
                    ui.icon_button("draft-copy", "copy", "复制全文")
                        .disabled(self.draft.read(cx).value().is_empty())
                        .on_click(cx.listener(|v, _, _, cx| {
                            v.copy(v.draft.read(cx).value().to_string(), cx)
                        })),
                )
                .child(
                    ui.icon_button("draft-history", "history", "历史记录")
                        .on_click(cx.listener(|v, _, _, cx| v.go(History, cx))),
                )
            });
        let max_w = if page == Draft {
            WORKBENCH_CONTENT_MAX_W * ui.ui_scale()
        } else {
            SETTINGS_CONTENT_MAX_W * ui.ui_scale()
        };
        let h_pad = if available_w < 720. * ui.ui_scale() {
            20. * ui.ui_scale()
        } else {
            32. * ui.ui_scale()
        };
        let content_w = (available_w.min(max_w) - h_pad * 2.).max(0.);
        let content = match page {
            Draft => self.editor(ui, hub, w, cx),
            InstalledPlugins => self.installed_plugins(ui, hub, content_w, cx),
            AddPlugins => self.add_plugins(ui, hub, cx),
            History => self.history(ui, hub, content_w, cx),
            Compare => self.compare(ui, hub, cx),
            Audio => self.audio(ui, hub, cx),
            Keys => self.keys(ui, hub, cx),
            General => self.general(ui, hub, cx),
            Appearance => self.appearance(ui, hub, cx),
            Intelligence => self.intelligence(ui, hub, cx),
            Vocabulary => self.vocabulary(ui, hub, cx),
            About => self.about(ui, hub, content_w, w, cx),
            Help => self.help(ui, hub, cx),
        };
        let reduce = cx.reduce_motion();
        let page_ease =
            motion::ease_emphasized(motion::progress(self.page_anim_start, 180.0, reduce));
        let notice_enter = motion::ease_emphasized(motion::progress(
            self.notice_anim_start,
            motion::DURATION_FAST_MS,
            reduce,
        ));
        let notice_exit = if self.notice_closing {
            motion::ease_out(motion::progress(self.notice_exit_start, 180.0, reduce))
        } else {
            0.0
        };
        let notice_vis = (notice_enter * (1.0 - notice_exit)).clamp(0.0, 1.0);
        let notice_offset = if self.notice_closing {
            -4.0 * notice_exit
        } else {
            -(1.0 - notice_enter) * 6.0
        };
        let is_draft_live = self.page() == Draft && hub.draft_active;
        let panel_dots = (self.page() == Draft).then(|| {
            motion::qoder_ambient_dots(
                ui,
                is_draft_live,
                hub.level,
                hub.anim_start.elapsed().as_secs_f32(),
                reduce,
            )
        });
        let panel_scroll = column().id(("panel-scroll", page as usize));
        #[cfg(feature = "screenshots")]
        let panel_scroll = panel_scroll.test_support();
        ui.panel()
            .relative()
            .rounded(ui.s(14.))
            .when(content_inset > 0.5, |p| p.pl(px(content_inset)))
            .when_some(panel_dots, |p, dots| p.child(dots))
            .child(head)
            .when(
                page.space() == Some(Space::Engines) && !sidebar_visible,
                |p| p.child(self.plugin_page_tabs(ui, hub, cx)),
            )
            .when(page == History && !sidebar_visible, |p| {
                p.child(self.history_toolbar(ui, hub, cx))
            })
            .when(page.space().is_none() && !sidebar_visible, |p| {
                p.child(self.settings_toolbar(ui, cx))
            })
            .child(
                panel_scroll
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .when(page == InstalledPlugins, |panel| {
                        panel.track_scroll(&self.installed_scroll)
                    })
                    .when(page == AddPlugins, |panel| {
                        panel.track_scroll(&self.import_scroll)
                    })
                    .when(page.space() == Some(Space::Engines), |panel| {
                        panel
                            .drag_over::<gpui_kit::ExternalPaths>(move |style, _, _, _| {
                                style.bg(ui.role("primary-bg"))
                            })
                            .on_drop(cx.listener(|view, paths: &gpui_kit::ExternalPaths, _, cx| {
                                view.drop_plugin_paths(paths, cx);
                            }))
                    })
                    .items_center()
                    .child(
                        content
                            .w_full()
                            .max_w(px(max_w))
                            .px(px(h_pad))
                            .relative()
                            .top(ui.s((1.0 - page_ease) * 6.0))
                            .pb(ui.s(32.))
                            .opacity(0.4 + 0.6 * page_ease)
                            .flex_shrink_0(),
                    ),
            )
            .when(
                page == InstalledPlugins && !self.selected_installed_plugins.is_empty(),
                |p| p.child(self.batch_uninstall_controls(ui, hub, cx)),
            )
            .when_some(self.notice.clone(), |p, text| {
                p.child(
                    row()
                        .absolute()
                        .top(ui.s(12. + notice_offset))
                        .px(ui.s(16.))
                        .left_0()
                        .right_0()
                        .justify_center()
                        .opacity(notice_vis)
                        .child(
                            row()
                                .px(ui.s(12.))
                                .min_w_0()
                                .py(ui.s(6.))
                                .min_h(ui.ctrl_h(32., 12.))
                                .rounded(ui.s(8.))
                                .bg(ui.text())
                                .text_color(ui.surface())
                                .shadow(ui.shadows("shadow-border").unwrap())
                                .text_size(ui.fs(12.))
                                .child(text),
                        ),
                )
            })
    }
}

impl Render for SettingsView {
    fn render(&mut self, w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.sync_logo_motion(cx);
        let ui = cx.qoder();
        let reduce = cx.reduce_motion();
        let about = self
            .about_dialog
            .as_ref()
            .map(|state| self.render_about_dialog(state, ui, w, cx));
        let space = self.page().space();
        let show_dock = space.is_some();
        let sidebar_visible = self.sidebar.visible(Self::logical_width(w, ui));
        if self.sidebar_target != sidebar_visible {
            self.sidebar_target = sidebar_visible;
            self.sidebar_anim.animate_to(
                if sidebar_visible { 1.0 } else { 0.0 },
                motion::ease_out,
                reduce,
            );
        }
        let sidebar_open = self.sidebar_openness(reduce);
        let dock_vis = self.dock_visibility(reduce);
        let scale = ui.ui_scale();
        let sidebar_inset = motion::lerp(4. * scale, SIDEBAR_DOCK_CLEARANCE * scale, dock_vis);
        let row_pl = motion::lerp(4. * scale, sidebar_inset, sidebar_open);
        let content_inset =
            motion::lerp(CONTENT_DOCK_CLEARANCE * scale, 0., sidebar_open) * dock_vis;
        let top = ui.role("window-top").blend(ui.role("shell"));
        let bottom = ui.role("window-bottom").blend(ui.role("shell"));
        let gradient = linear_gradient(
            180.,
            linear_color_stop(top, 0.),
            linear_color_stop(bottom, 1.),
        );
        let hub = self.hub.read(cx);
        let live_wave = (self.meter && self.page() == Audio)
            || (hub.draft_active && self.page() == Draft)
            || (hub.compare.active && self.page() == Compare);
        let update_anim_visible = (self.page() == About
            && matches!(
                hub.update_state,
                UpdateState::Checking
                    | UpdateState::Downloading { .. }
                    | UpdateState::Applying { .. }
            ))
            || (show_dock && matches!(hub.update_state, UpdateState::Downloading { .. }));
        let async_busy = (self.page() == Intelligence
            && (matches!(hub.llm_test, AsyncStatus::Busy)
                || matches!(hub.jev_test, AsyncStatus::Busy)))
            || (self.page() == InstalledPlugins
                && self
                    .editing_plugin
                    .as_ref()
                    .is_some_and(|id| matches!(hub.plugin_tests.get(id), Some(AsyncStatus::Busy))))
            || (self.page() == AddPlugins
                && (hub.is_index_loading()
                    || matches!(hub.plugin_import_status, ImportStatus::Busy)))
            || (self.page() == Keys && hub.recording_mode.is_some())
            || update_anim_visible;
        let page_animating = motion::progress(self.page_anim_start, 180.0, reduce) < 1.0;
        let drawer_animating =
            motion::progress(self.drawer_anim_start, motion::DURATION_LAYOUT_MS, reduce) < 1.0;
        let review_animating =
            motion::progress(self.review_anim_start, motion::DURATION_BASE_MS, reduce) < 1.0;
        let notice_animating = self.notice.is_some()
            && (motion::progress(self.notice_anim_start, motion::DURATION_FAST_MS, reduce) < 1.0
                || (self.notice_closing
                    && motion::progress(self.notice_exit_start, 180.0, reduce) < 1.0));
        let theme_fade_t = if self.theme_fade_color.is_some() {
            motion::progress(
                self.theme_fade_start,
                motion::DURATION_THEME_FADE_MS,
                reduce,
            )
        } else {
            1.0
        };
        if theme_fade_t >= 1.0 {
            self.theme_fade_color = None;
        }
        let theme_fading = self.theme_fade_color.is_some() && theme_fade_t < 1.0;

        if self.window_visible
            && (live_wave
                || async_busy
                || self.sidebar_anim.is_active(reduce)
                || self.dock_morph.is_active(reduce)
                || self.dock_space.is_active(reduce)
                || self.dock_vis.is_active(reduce)
                || page_animating
                || drawer_animating
                || review_animating
                || notice_animating
                || theme_fading)
            && !reduce
        {
            w.request_animation_frame();
        }
        let width = Self::sidebar_width(w, ui);
        let available_w = f32::from(w.viewport_size().width)
            - row_pl
            - 4. * scale
            - width * sidebar_open
            - content_inset;
        let theme_veil = self
            .theme_fade_color
            .filter(|_| !reduce && theme_fade_t < 1.0)
            .map(|c| {
                let alpha = (1.0 - motion::ease_out(theme_fade_t)) * 0.52;
                div().absolute().inset_0().bg(hsla(c.h, c.s, c.l, alpha))
            });

        column()
            .relative()
            .size_full()
            .overflow_hidden()
            .bg(gradient)
            .text_size(ui.fs(14.))
            .line_height(ui.fs(21.))
            .text_color(ui.text())
            .child(self.titlebar(ui, sidebar_visible, w, cx))
            .child(
                row()
                    .relative()
                    .min_h_0()
                    .flex_1()
                    .pl(px(row_pl))
                    .pr(ui.s(4.))
                    .pb(ui.s(4.))
                    .when(sidebar_open > 0.01, |r| {
                        let inner = match space {
                            Some(Space::Workbench) => self.workbench_sidebar(ui, hub, width, cx),
                            Some(Space::Engines) => self.engines_sidebar(ui, hub, width, cx),
                            Some(Space::History) => self.history_sidebar(ui, hub, width, cx),
                            None => self.settings_sidebar(ui, hub, width, cx),
                        };
                        r.child(
                            div()
                                .w(px(width * sidebar_open))
                                .flex_shrink_0()
                                .h_full()
                                .overflow_hidden()
                                .opacity(sidebar_open.powf(0.75))
                                .child(inner),
                        )
                    })
                    .child(self.panel(ui, available_w, content_inset, sidebar_open > 0.01, w, cx)),
            )
            .when(dock_vis > 0.01, |root| {
                let dock_left = motion::lerp(
                    -(metrics::DOCK_WIDTH as f32 + 10.) * scale,
                    DOCK_INSET * scale,
                    dock_vis,
                );
                root.child(
                    column()
                        .absolute()
                        .left(px(dock_left))
                        .top(ui.s(DOCK_TOP_INSET))
                        .bottom(ui.s(DOCK_BOTTOM_INSET))
                        .w(ui.s(metrics::DOCK_WIDTH as f32))
                        .opacity(dock_vis)
                        .child(self.dock(ui, hub, w, cx)),
                )
            })
            .when_some(theme_veil, |root, veil| root.child(veil))
            .children(about)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn sidebar_remembers_preferences_for_each_width() {
        let mut s = Sidebar::default();
        assert!(s.visible(1240.));
        assert!(!s.visible(720.));
        s.toggle(720.);
        assert!(s.visible(720.));
        s.toggle(1240.);
        assert!(!s.visible(1240.));
        assert!(s.visible(720.));
    }
    #[test]
    fn theme_palette_resolution_covers_all_families() {
        for family in ThemeFamily::ALL {
            let light = crate::ui::resolve_palette("light", family, true);
            let dark = crate::ui::resolve_palette("dark", family, false);
            assert!(
                QTheme::native(light).is_some(),
                "missing light palette {light}"
            );
            assert!(
                QTheme::native(dark).is_some(),
                "missing dark palette {dark}"
            );
            assert_eq!(crate::ui::resolve_palette("system", family, false), light);
            assert_eq!(crate::ui::resolve_palette("system", family, true), dark);
        }
    }
}
