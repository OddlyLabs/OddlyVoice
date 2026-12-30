use super::*;
use crate::history::Delivery;
#[cfg(feature = "screenshots")]
use gpui_kit::TestSupportExt as _;
use gpui_kit::{
    Hsla,
    component::{Icon, tooltip::Tooltip},
};

const MENU_ICON: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round"><path d="M3 5h18M3 12h18M3 19h18"/></svg>"#;

struct DockPalette {
    surface: Hsla,
    border: Hsla,
    fg: Hsla,
    active_fg: Hsla,
    active_bg: Hsla,
    divider: Hsla,
}

impl DockPalette {
    /// 对齐 Qoder 0.6.12 split-dock 视觉配色：支持跟随当前主题家族 / 浅色胶囊 / 深色胶囊，并支持真 Alpha 透明度
    fn resolve(ui: QTheme, family: ThemeFamily, mode: DockAppearance, opacity_pct: u8) -> Self {
        let alpha = (opacity_pct.clamp(40, 100) as f32) / 100.0;
        let with_alpha = |mut c: Hsla, a: f32| -> Hsla {
            c.a *= a;
            c
        };
        let dark_dock = match mode {
            DockAppearance::App => ui.is_dark(),
            DockAppearance::Light => false,
            DockAppearance::Dark => true,
        };
        if dark_dock == ui.is_dark() {
            let base = if ui.is_dark() {
                ui.role("bg-elevated")
            } else {
                ui.surface()
            };
            Self {
                surface: with_alpha(base, alpha),
                border: with_alpha(ui.role("border-secondary"), (alpha + 0.14).min(1.0)),
                fg: ui.subtle(),
                active_fg: ui.primary(),
                active_bg: with_alpha(ui.role("primary-bg"), (alpha + 0.12).min(1.0)),
                divider: with_alpha(ui.role("border-secondary"), 0.85),
            }
        } else {
            let alt_ui = QTheme::native(family.palette_id(dark_dock)).unwrap();
            let base = if dark_dock {
                alt_ui.role("bg-elevated")
            } else {
                alt_ui.surface()
            };
            let active_role = if dark_dock { "fill" } else { "primary-bg" };
            Self {
                surface: with_alpha(base, alpha),
                border: with_alpha(alt_ui.role("border-secondary"), (alpha + 0.14).min(1.0)),
                fg: alt_ui.subtle(),
                active_fg: ui.primary(),
                active_bg: with_alpha(alt_ui.role(active_role), (alpha + 0.12).min(1.0)),
                divider: with_alpha(alt_ui.role("border-secondary"), 0.85),
            }
        }
    }
}

impl SettingsView {
    pub(super) fn titlebar(
        &self,
        ui: QTheme,
        visible: bool,
        w: &Window,
        cx: &Context<Self>,
    ) -> Div {
        let mut title = row()
            .h(ui.s(metrics::TITLEBAR_HEIGHT as f32))
            .flex_shrink_0()
            .pl(ui.s(12.))
            .gap(ui.s(6.))
            .text_color(ui.subtle())
            .child(
                ui.icon_button(
                    "toggle-sidebar",
                    if visible {
                        "layout-sidebar-left-collapse"
                    } else {
                        "layout-sidebar-left-expand"
                    },
                    if visible {
                        "收起侧栏"
                    } else {
                        "展开侧栏"
                    },
                )
                .track_focus(&self.sidebar_toggle)
                .aria_expanded(visible)
                .on_click(cx.listener(|v, _, w, cx| v.toggle_sidebar(w, cx))),
            )
            .child(
                ui.icon_button("back", "arrow-left", "后退")
                    .disabled(self.navigation.history_page(false).is_none())
                    .on_click(cx.listener(|v, _, _, cx| v.navigate(false, cx))),
            )
            .child(
                ui.icon_button("forward", "arrow-right", "前进")
                    .disabled(self.navigation.history_page(true).is_none())
                    .on_click(cx.listener(|v, _, _, cx| v.navigate(true, cx))),
            );
        let owner = cx.weak_entity();
        title = title.child(
            MenuButton::new("app-menu")
                .ghost()
                .accessibility_label("主菜单")
                .tooltip("主菜单")
                .size(ui.s(30.))
                .ml(ui.s(3.))
                .child(Icon::default().data(MENU_ICON).size(ui.s(16.)))
                .dropdown_menu(move |menu, w, cx| {
                    let owner = owner.clone();
                    let action = move |name: &'static str,
                                       f: fn(
                        &mut SettingsView,
                        &mut Window,
                        &mut Context<SettingsView>,
                    )| {
                        let owner = owner.clone();
                        PopupMenuItem::new(name).on_click(move |_, w, cx| {
                            let _ = owner.update(cx, |v, cx| f(v, w, cx));
                        })
                    };
                    let edit = action.clone();
                    let view = action.clone();
                    let plugins = action.clone();
                    menu.item(action("新建听写", SettingsView::new_draft))
                        .item(action("历史记录", |v, _, cx| v.go(History, cx)))
                        .item(action("搜索历史记录", SettingsView::open_search))
                        .separator()
                        .submenu("编辑", w, cx, move |m, _, _| {
                            m.item(edit("全选草稿", |v, w, cx| {
                                v.go(Draft, cx);
                                if v.page() == Draft {
                                    v.draft.update(cx, |s, cx| {
                                        s.focus(w, cx);
                                        s.select_all(w, cx);
                                    });
                                }
                            }))
                            .item(edit("复制全文", |v, _, cx| {
                                v.copy(v.draft.read(cx).value().to_string(), cx)
                            }))
                        })
                        .submenu("视图", w, cx, move |m, _, _| {
                            m.item(view(
                                if visible {
                                    "收起侧栏"
                                } else {
                                    "展开侧栏"
                                },
                                SettingsView::toggle_sidebar,
                            ))
                            .item(view(
                                if ui.is_dark() {
                                    "切换到浅色"
                                } else {
                                    "切换到深色"
                                },
                                |v, _, cx| v.toggle_theme(cx),
                            ))
                            .item(view("外观与主题", |v, _, cx| v.go(Appearance, cx)))
                            .separator()
                            .item(view("放大界面 (Ctrl +)", |v, _, cx| {
                                v.adjust_ui_scale(5, cx)
                            }))
                            .item(view("缩小界面 (Ctrl -)", |v, _, cx| {
                                v.adjust_ui_scale(-5, cx)
                            }))
                            .item(view("重置缩放 (Ctrl 0)", |v, _, cx| {
                                v.reset_ui_scale(cx)
                            }))
                        })
                        .submenu("插件管理", w, cx, move |m, _, _| {
                            m.item(plugins("已安装插件", |v, _, cx| {
                                v.go(InstalledPlugins, cx)
                            }))
                            .item(plugins("添加插件", |v, _, cx| v.go(AddPlugins, cx)))
                            .item(plugins("渠道对比", |v, _, cx| v.go(Compare, cx)))
                        })
                        .separator()
                        .item(action("通用设置", |v, _, cx| v.go(General, cx)))
                        .item(action("智能定稿", |v, _, cx| v.go(Intelligence, cx)))
                        .item(action("麦克风与声音", |v, _, cx| v.go(Audio, cx)))
                        .item(action("快捷键", |v, _, cx| v.go(Keys, cx)))
                        .separator()
                        .item(action("使用帮助", |v, _, cx| v.go(Help, cx)))
                        .item(action("检查更新", |v, _, cx| {
                            v.hub.read(cx).check_for_updates(true);
                            v.go(About, cx);
                        }))
                        .item(action("关于 OddlyVoice", |_v, w, cx| {
                            // Wait for the menu to return focus to its trigger.
                            cx.on_next_frame(w, SettingsView::open_about);
                        }))
                        .separator()
                        .item(action("退出 OddlyVoice", |_, _, cx| cx.quit()))
                }),
        );
        title = title.child(
            row()
                .flex_1()
                .h_full()
                .window_control_area(WindowControlArea::Drag),
        );
        let max_label = if w.is_maximized() {
            "还原窗口"
        } else {
            "最大化窗口"
        };
        for (area, glyph, id, tip) in [
            (WindowControlArea::Min, "minus", "min", "最小化"),
            (
                WindowControlArea::Max,
                if w.is_maximized() {
                    "window-minimize"
                } else {
                    "square"
                },
                "max",
                max_label,
            ),
            (WindowControlArea::Close, "x", "close", "隐藏到托盘"),
        ] {
            title = title.child(
                row()
                    .id(id)
                    .justify_center()
                    .w(ui.s(44.))
                    .h_full()
                    .window_control_area(area)
                    .tooltip(move |w, cx| Tooltip::new(tip).build(w, cx))
                    .hover(move |s| {
                        if area == WindowControlArea::Close {
                            s.bg(ui.role("error")).text_color(gpui_kit::white())
                        } else {
                            s.bg(ui.role("sidebar-active"))
                        }
                    })
                    .child(icon(glyph).size(ui.s(if id == "max" { 13. } else { 16. }))),
            );
        }
        title
    }

    /// 左侧悬浮导航栏（Dock）：适配 Qoder 0.6.12 双胶囊（Split Dock）升级设计。
    pub(super) fn dock(&self, ui: QTheme, hub: &AppHub, w: &Window, cx: &Context<Self>) -> Div {
        let s = &hub.snapshot_settings;
        let p = DockPalette::resolve(ui, s.theme_family, s.dock_appearance, s.dock_opacity);
        let active_space = self.page().space();
        let reduce = cx.reduce_motion();
        let join = self.dock_join_progress(reduce);
        let active_slot = self.dock_space_slot(reduce);
        let elapsed = hub.anim_start.elapsed().as_secs_f32();
        let scale = ui.ui_scale();

        let capsule = || {
            column()
                .w_full()
                .items_center()
                .gap(ui.s(4.))
                .p(ui.s(4.))
                .rounded(ui.s(15.))
                .border_1()
                .border_color(p.border)
                .bg(p.surface)
                .shadow(ui.shadows("shadow-forge-card").unwrap())
        };

        let mut nav_items = column().relative().w_full().items_center().gap(ui.s(4.));
        if active_space.is_some() {
            nav_items = nav_items.child(
                div()
                    .absolute()
                    .top(ui.s(active_slot * 32.0))
                    .left_0()
                    .right_0()
                    .mx_auto()
                    .size(ui.s(28.))
                    .rounded(ui.s(8.))
                    .bg(p.active_bg),
            );
        }
        for (id, space, glyph, label) in [
            (
                "dock-workbench",
                Space::Workbench,
                "microphone",
                "听写工作台",
            ),
            ("dock-engines", Space::Engines, "puzzle", "插件管理"),
            ("dock-history", Space::History, "history", "历史记录"),
        ] {
            let selected = active_space == Some(space);
            let pending = space == Space::Engines && hub.pending_import_count() > 0;
            nav_items = nav_items.child(
                div()
                    .relative()
                    .child(
                        ui.icon_button(
                            id,
                            glyph,
                            if pending {
                                "插件管理，有待确认的安装"
                            } else {
                                label
                            },
                        )
                        .selected(selected)
                        .aria_selected(selected)
                        .size(ui.s(28.))
                        .rounded(ui.s(8.))
                        .text_color(if selected { p.active_fg } else { p.fg })
                        .on_click(cx.listener(move |v, _, _, cx| v.activate_space(space, cx))),
                    )
                    .when(pending, |d| {
                        d.child(
                            div()
                                .absolute()
                                .top(ui.s(2.))
                                .right(ui.s(2.))
                                .child(status_dot(ui.role("warning"), 5.)),
                        )
                    }),
            );
        }

        let (mode, tip) = if ui.is_dark() {
            ("sun", "切换到浅色")
        } else {
            ("moon", "切换到深色")
        };
        let theme_btn = ui
            .icon_button("theme", mode, tip)
            .size(ui.s(28.))
            .rounded(ui.s(8.))
            .text_color(p.fg)
            .on_click(cx.listener(|v, _, _, cx| v.toggle_theme(cx)));
        let settings_btn = ui
            .icon_button("open-settings", "settings", "设置")
            .size(ui.s(28.))
            .rounded(ui.s(8.))
            .text_color(p.fg)
            .on_click(cx.listener(|v, _, _, cx| v.open_settings(cx)));

        let update_btn = match &hub.update_state {
            UpdateState::Available(info) => {
                let tip_txt = format!("发现新版本 v{}，点击下载更新", info.version);
                Some(
                    ui.button("dock-update", Variant::Primary, Size::Small)
                        .size(ui.s(26.))
                        .px_0()
                        .rounded_full()
                        .accessibility_label(tip_txt.clone())
                        .tooltip(move |w, cx| Tooltip::new(tip_txt.clone()).build(w, cx))
                        .child(icon("download").size(ui.s(14.)))
                        .on_click(
                            cx.listener(|v, _, _, cx| v.hub.read(cx).download_available_update()),
                        ),
                )
            }
            UpdateState::Downloading { info, progress, .. } => {
                let tip_txt = format!("正在下载 v{}（{:.0}%）", info.version, progress * 100.);
                Some(
                    ui.button("dock-update", Variant::Secondary, Size::Small)
                        .size(ui.s(26.))
                        .px_0()
                        .rounded_full()
                        .disabled(true)
                        .accessibility_label(tip_txt.clone())
                        .tooltip(move |w, cx| Tooltip::new(tip_txt.clone()).build(w, cx))
                        .child(motion::qoder_thinking_matrix(
                            ui.primary(),
                            elapsed,
                            f32::from(ui.s(12.0)),
                            reduce,
                        )),
                )
            }
            UpdateState::Ready { info, .. } => {
                let tip_txt = format!("v{} 已就绪，点击一键重启更新", info.version);
                Some(
                    ui.button("dock-update", Variant::Primary, Size::Small)
                        .size(ui.s(26.))
                        .px_0()
                        .rounded_full()
                        .accessibility_label(tip_txt.clone())
                        .tooltip(move |w, cx| Tooltip::new(tip_txt.clone()).build(w, cx))
                        .child(icon("refresh").size(ui.s(14.)))
                        .on_click(cx.listener(|v, _, _, cx| {
                            v.hub.update(cx, |h, cx| h.apply_update_and_restart(cx))
                        })),
                )
            }
            _ => None,
        };

        let dock = column().id("floating-dock").size_full().items_center();
        let content = if join >= 0.995 {
            let merged = capsule()
                .child(nav_items)
                .child(
                    ui.button("dock-split-toggle", Variant::Ghost, Size::Small)
                        .w(ui.s(28.))
                        .h(ui.s(12.))
                        .px_0()
                        .rounded(ui.s(4.))
                        .accessibility_label("拆分为上下分体悬浮栏")
                        .tooltip(|w, cx| Tooltip::new("拆分为上下分体悬浮栏").build(w, cx))
                        .on_click(
                            cx.listener(|v, _, _, cx| v.update(cx, |s| s.dock_joined = false)),
                        )
                        .child(div().w(ui.s(16.)).h(px(2.)).rounded_full().bg(p.divider)),
                )
                .child(theme_btn)
                .child(settings_btn)
                .when_some(update_btn, |c, btn| c.child(btn));
            dock.justify_start().child(merged)
        } else {
            let has_update_btn = update_btn.is_some();
            let top = capsule().child(nav_items);
            let bottom = capsule()
                .child(theme_btn)
                .child(settings_btn)
                .when_some(update_btn, |c, btn| c.child(btn));
            if join <= 0.005 {
                let mut dots_top = column().items_center().gap(ui.s(6.)).py(ui.s(6.));
                let mut dots_bot = column().items_center().gap(ui.s(6.)).py(ui.s(6.));
                for _ in 0..3 {
                    dots_top =
                        dots_top.child(div().w(px(1.5)).h(ui.s(4.)).rounded_full().bg(p.divider));
                    dots_bot =
                        dots_bot.child(div().w(px(1.5)).h(ui.s(4.)).rounded_full().bg(p.divider));
                }
                let connector = column()
                    .group("dock-connector")
                    .flex_1()
                    .min_h(ui.s(24.))
                    .w_full()
                    .items_center()
                    .justify_center()
                    .gap(ui.s(4.))
                    .child(dots_top)
                    .child(
                        div()
                            .opacity(0.0)
                            .group_hover("dock-connector", |s| s.opacity(1.0))
                            .child(
                                ui.button("dock-split-toggle", Variant::Ghost, Size::Small)
                                    .size(ui.s(20.))
                                    .px_0()
                                    .rounded_full()
                                    .bg(p.surface)
                                    .border_1()
                                    .border_color(p.border)
                                    .text_color(p.fg)
                                    .accessibility_label("合并悬浮栏")
                                    .tooltip(|w, cx| Tooltip::new("合并悬浮栏").build(w, cx))
                                    .on_click(cx.listener(|v, _, _, cx| {
                                        v.update(cx, |s| s.dock_joined = true)
                                    }))
                                    .child(icon("chevron-up").size(ui.s(11.))),
                            ),
                    )
                    .child(dots_bot);

                dock.child(top).child(connector).child(bottom)
            } else {
                let dock_h = (f32::from(w.viewport_size().height)
                    - (DOCK_TOP_INSET + DOCK_BOTTOM_INSET) * scale)
                    .max(200.0 * scale);
                let top_h = 102.0 * scale;
                let bot_h = (if has_update_btn { 100.0 } else { 70.0 }) * scale;
                let max_gap = (dock_h - top_h - bot_h).max(24.0 * scale);
                let cur_gap = motion::lerp(max_gap, 4.0 * scale, join);
                let conn_alpha = (1.0 - join * 1.45).clamp(0.0, 1.0);
                let mut dots = column().items_center().gap(ui.s(6.)).opacity(conn_alpha);
                for _ in 0..3 {
                    dots = dots.child(div().w(px(1.5)).h(ui.s(4.)).rounded_full().bg(p.divider));
                }
                let spacer = column()
                    .w_full()
                    .h(px(cur_gap))
                    .flex_shrink_0()
                    .overflow_hidden()
                    .items_center()
                    .justify_center()
                    .when(cur_gap > 28.0 * scale, |c| c.child(dots));

                dock.justify_start().child(top).child(spacer).child(bottom)
            }
        };
        column().size_full().child(content)
    }

    fn sidebar_column(ui: QTheme, width: f32) -> Div {
        column()
            .w(px(width))
            .flex_shrink_0()
            .h_full()
            .pt(ui.s(6.))
            .pl(ui.s(4.))
            .pr(ui.s(10.))
    }

    pub(super) fn workbench_sidebar(
        &self,
        ui: QTheme,
        hub: &AppHub,
        width: f32,
        cx: &Context<Self>,
    ) -> Div {
        let s = &hub.snapshot_settings;
        let nav = |id: &'static str, glyph: &'static str, name: &'static str, active: bool| {
            ui.nav_item(id, glyph, name, active)
                .aria_selected(active)
                .h(ui.ctrl_h(35., 14.))
                .text_size(ui.fs(14.))
                .px(ui.s(10.))
                .gap(ui.s(8.))
        };
        let mut list = column()
            .id("sidebar-links")
            .min_h_0()
            .flex_1()
            .gap(ui.s(2.))
            .overflow_y_scroll()
            .child(
                nav("new", "plus", "新建听写", false)
                    .on_click(cx.listener(|v, _, w, cx| v.new_draft(w, cx))),
            )
            .child(
                nav("wb-draft", "microphone", "语音听写", self.page() == Draft)
                    .on_click(cx.listener(|v, _, _, cx| v.go(Draft, cx))),
            )
            .child(
                nav("wb-search", "search", "搜索历史", false)
                    .on_click(cx.listener(|v, _, w, cx| v.open_search(w, cx))),
            );
        list = list.child(
            row()
                .flex_shrink_0()
                .px(ui.s(8.))
                .mt(ui.s(16.))
                .mb(ui.s(4.))
                .justify_between()
                .child(
                    div()
                        .text_size(ui.fs(12.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(ui.role("text-tertiary"))
                        .child("最近听写"),
                )
                .when(!hub.history.is_empty(), |r| {
                    r.child(
                        ui.button("wb-all-history", Variant::Ghost, Size::Small)
                            .h(ui.ctrl_h(20., 11.))
                            .px(ui.s(4.))
                            .text_size(ui.fs(11.))
                            .text_color(ui.subtle())
                            .child("全部")
                            .on_click(cx.listener(|v, _, _, cx| v.go(History, cx))),
                    )
                }),
        );
        if hub.history.is_empty() {
            list = list.child(
                div()
                    .text_color(ui.subtle())
                    .px(ui.s(8.))
                    .text_size(ui.fs(12.))
                    .child(if s.history_enabled {
                        "暂无听写记录"
                    } else {
                        "历史记录已关闭"
                    }),
            );
        }
        for (i, item) in hub.history.iter().take(8).enumerate() {
            let text = item.text.clone();
            list = list.child(
                ui.button(("recent", i), Variant::Ghost, Size::Medium)
                    .justify_start()
                    .px(ui.s(8.))
                    .w_full()
                    .text_color(ui.subtle())
                    .child(div().flex_1().min_w_0().truncate().child(text.clone()))
                    .on_click(cx.listener(move |v, _, w, cx| {
                        v.go(History, cx);
                        if v.page() == History {
                            v.history_filter = HistoryFilter::All;
                            v.query.update(cx, |q, cx| q.set_value(text.clone(), w, cx));
                        }
                    })),
            );
        }
        let stopped = hub
            .hk
            .unavailable
            .load(std::sync::atomic::Ordering::Acquire);
        let state = if stopped {
            "听写服务已停止"
        } else if !hub.hooks_ready {
            "快捷键暂不可用"
        } else if hub.paused {
            "已暂停监听"
        } else {
            "快捷键已启用"
        };
        let pulsing = !stopped
            && hub.hooks_ready
            && !hub.paused
            && (hub.draft_active || hub.hud.kind == HudKind::Listen || hub.pick.recording);
        let elapsed = hub.anim_start.elapsed().as_secs_f32();
        let reduce = cx.reduce_motion();
        Self::sidebar_column(ui, width)
            .pb(ui.s(4.))
            .gap(ui.s(10.))
            .child(list)
            .child(
                ui.button("pause", Variant::Ghost, Size::Medium)
                    .accessibility_label(if hub.paused {
                        "恢复快捷键监听"
                    } else {
                        "暂停快捷键监听"
                    })
                    .gap(ui.s(9.))
                    .px(ui.s(10.))
                    .h_auto()
                    .min_h(ui.ctrl_h(54., 30.))
                    .py(ui.s(8.))
                    .line_height(ui.fs(19.))
                    .rounded(ui.s(10.))
                    .bg(ui.surface())
                    .border_1()
                    .border_color(ui.border())
                    .shadow(ui.shadows("shadow-forge-card").unwrap())
                    .cursor_pointer()
                    .hover(move |a| a.bg(ui.role("bg-elevated")))
                    .on_click(
                        cx.listener(|v, _, _, cx| v.hub.update(cx, |h, cx| h.toggle_pause(cx))),
                    )
                    .child(
                        row()
                            .size(ui.s(28.))
                            .justify_center()
                            .rounded(ui.s(7.))
                            .bg(ui.role("fill-secondary"))
                            .child(
                                icon(if hub.paused {
                                    "player-play"
                                } else {
                                    "microphone"
                                })
                                .size(ui.s(15.)),
                            ),
                    )
                    .child(
                        column()
                            .flex_1()
                            .child(
                                row()
                                    .gap(ui.s(6.))
                                    .child(state)
                                    .child(motion::qoder_pulse_dot(
                                        ui.role(if stopped || !hub.hooks_ready || hub.paused {
                                            "warning"
                                        } else {
                                            "success"
                                        }),
                                        6.,
                                        pulsing,
                                        elapsed,
                                        reduce,
                                    )),
                            )
                            .child(
                                div()
                                    .text_size(ui.fs(11.))
                                    .text_color(ui.subtle())
                                    .truncate()
                                    .child(if stopped {
                                        "请重启 OddlyVoice".to_owned()
                                    } else if !hub.hooks_ready {
                                        "正在重试".to_owned()
                                    } else if hub.paused {
                                        "点击恢复".to_owned()
                                    } else {
                                        format!("长按 {} · 点击暂停", s.hold_name())
                                    }),
                            ),
                    )
                    .child(
                        icon("chevron-right")
                            .text_color(ui.subtle())
                            .size(ui.s(14.)),
                    ),
            )
    }

    pub(super) fn plugin_page_tabs(&self, ui: QTheme, hub: &AppHub, cx: &Context<Self>) -> Div {
        let pending = hub.pending_import_count();
        let mut tabs = row().px(ui.s(16.)).pb(ui.s(8.)).gap(ui.s(6.)).flex_wrap();
        for (id, page) in PLUGIN_PAGES {
            let (glyph, label) = page.info();
            let active = self.page() == page;
            tabs = tabs.child(
                ui.button(
                    id,
                    if active {
                        Variant::Secondary
                    } else {
                        Variant::Ghost
                    },
                    Size::Small,
                )
                .accessibility_label(label)
                .selected(active)
                .aria_selected(active)
                .child(icon(glyph).size(ui.s(14.)))
                .child(label)
                .when(page == AddPlugins && pending > 0, |b| {
                    b.child(ui.badge(format!("{pending}"), Tone::Warning))
                })
                .on_click(cx.listener(move |v, _, _, cx| v.go(page, cx))),
            );
        }
        tabs
    }

    fn sidebar_link(
        &self,
        ui: QTheme,
        id: &'static str,
        page: Page,
        cx: &Context<Self>,
    ) -> gpui_kit::base::Button {
        let active = self.page() == page;
        ui.button(id, Variant::Ghost, Size::Medium)
            .w_full()
            .h(ui.ctrl_h(35., 14.))
            .text_size(ui.fs(14.))
            .px(ui.s(10.))
            .gap(ui.s(8.))
            .rounded(ui.s(8.))
            .accessibility_label(page.info().1)
            .selected(active)
            .aria_selected(active)
            .text_color(if active { ui.text() } else { ui.subtle() })
            .when(active, |b| b.bg(ui.role("sidebar-active")))
            .on_click(cx.listener(move |v, _, _, cx| v.go(page, cx)))
    }

    /// 插件管理常驻侧栏。
    pub(super) fn engines_sidebar(
        &self,
        ui: QTheme,
        hub: &AppHub,
        width: f32,
        cx: &Context<Self>,
    ) -> Div {
        let reviews = hub.pending_import_count();
        let item = |id: &'static str, page: Page, count: usize| {
            let (glyph, label) = page.info();
            self.sidebar_link(ui, id, page, cx)
                .child(icon(glyph).size(ui.s(15.)).text_color(ui.subtle()))
                .child(div().flex_1().min_w_0().truncate().child(label))
                .when(count > 0, |b| {
                    let tone = if page == AddPlugins {
                        Tone::Warning
                    } else {
                        Tone::Neutral
                    };
                    b.child(ui.badge(format!("{count}"), tone))
                })
        };

        let mut list = column()
            .id("engines-nav-links")
            .min_h_0()
            .flex_1()
            .gap(ui.s(2.))
            .overflow_y_scroll();
        for (id, page) in PLUGIN_PAGES {
            let count = match page {
                InstalledPlugins => hub.plugins.len(),
                AddPlugins => reviews,
                _ => 0,
            };
            list = list.child(item(id, page, count));
        }
        #[cfg(feature = "screenshots")]
        let list = list.test_support();

        Self::sidebar_column(ui, width)
            .pb(ui.s(6.))
            .gap(ui.s(6.))
            .child(
                row()
                    .h(ui.ctrl_h(32., 14.))
                    .px(ui.s(8.))
                    .flex_shrink_0()
                    .font_weight(FontWeight::MEDIUM)
                    .text_size(ui.fs(14.))
                    .child("插件管理"),
            )
            .child(list)
    }

    fn history_channels(hub: &AppHub) -> Vec<(String, String, String, usize)> {
        let mut channels: Vec<(String, String, String, usize)> = Vec::new();
        for it in hub.history.iter() {
            if let Some(channel) = channels
                .iter_mut()
                .find(|channel| channel.0 == it.provider_id)
            {
                channel.3 += 1;
            } else {
                channels.push((
                    it.provider_id.clone(),
                    it.provider_name.clone(),
                    it.provider_icon.clone(),
                    1,
                ));
            }
        }
        channels
    }

    pub(super) fn history_toolbar(&self, ui: QTheme, hub: &AppHub, cx: &Context<Self>) -> Div {
        let active = self.history_filter.clone();
        let label = match &active {
            HistoryFilter::All => "全部记录".to_string(),
            HistoryFilter::Delivery(status) => status.label().to_string(),
            HistoryFilter::Provider(id) => provider_title(&hub.plugins, id),
        };
        let mut filters = vec![
            (HistoryFilter::All, "全部记录".to_string()),
            (
                HistoryFilter::Delivery(Delivery::Sent),
                Delivery::Sent.label().into(),
            ),
            (
                HistoryFilter::Delivery(Delivery::Draft),
                Delivery::Draft.label().into(),
            ),
            (
                HistoryFilter::Delivery(Delivery::Copied),
                Delivery::Copied.label().into(),
            ),
            (
                HistoryFilter::Delivery(Delivery::Incomplete),
                Delivery::Incomplete.label().into(),
            ),
        ];
        filters.extend(
            Self::history_channels(hub)
                .into_iter()
                .map(|(id, name, _, _)| (HistoryFilter::Provider(id), name)),
        );
        let owner = cx.weak_entity();
        row()
            .px(ui.s(16.))
            .pb(ui.s(8.))
            .gap(ui.s(8.))
            .flex_wrap()
            .child(div().flex_1().min_w(ui.s(148.)).child(ui.search_input(
                "history-query",
                &self.query,
                "搜索历史",
            )))
            .child(
                MenuButton::new("history-filter")
                    .ghost()
                    .accessibility_label("筛选历史记录")
                    .dropdown_caret(true)
                    .h(ui.ctrl_h(28., 13.))
                    .child(div().max_w(ui.s(120.)).truncate().child(label))
                    .dropdown_menu(move |mut menu, _, _| {
                        for (filter, label) in &filters {
                            let selected = filter == &active;
                            let filter = filter.clone();
                            let owner = owner.clone();
                            menu = menu.item(
                                PopupMenuItem::new(label.clone())
                                    .checked(selected)
                                    .on_click(move |_, _, cx| {
                                        let _ = owner.update(cx, |v, cx| {
                                            v.history_filter = filter.clone();
                                            cx.notify();
                                        });
                                    }),
                            );
                        }
                        menu
                    }),
            )
    }

    /// 历史记录侧栏提供搜索、投递状态和识别渠道筛选。
    pub(super) fn history_sidebar(
        &self,
        ui: QTheme,
        hub: &AppHub,
        width: f32,
        cx: &Context<Self>,
    ) -> Div {
        let s = &hub.snapshot_settings;
        let total = hub.history.len();
        let filter_item = |id: gpui_kit::ElementId,
                           glyph: &'static str,
                           label: String,
                           count: usize,
                           filter: HistoryFilter| {
            let active = self.history_filter == filter;
            ui.button(id, Variant::Ghost, Size::Medium)
                .w_full()
                .h(ui.ctrl_h(30., 13.))
                .px(ui.s(8.))
                .gap(ui.s(8.))
                .rounded(ui.s(8.))
                .accessibility_label(label.clone())
                .selected(active)
                .aria_selected(active)
                .text_color(if active { ui.text() } else { ui.subtle() })
                .when(active, |b| b.bg(ui.role("sidebar-active")))
                .on_click(cx.listener(move |v, _, _, cx| {
                    v.history_filter = filter.clone();
                    cx.notify();
                }))
                .child(icon(glyph).size(ui.s(15.)).text_color(ui.subtle()))
                .child(div().flex_1().min_w_0().truncate().child(label))
                .child(
                    div()
                        .text_size(ui.fs(11.))
                        .text_color(ui.role("text-tertiary"))
                        .child(format!("{count}")),
                )
        };
        let group = |title: &'static str| {
            div()
                .flex_shrink_0()
                .px(ui.s(8.))
                .mt(ui.s(14.))
                .mb(ui.s(4.))
                .text_size(ui.fs(12.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(ui.role("text-tertiary"))
                .child(title)
        };

        let mut list = column()
            .id("history-nav-links")
            .min_h_0()
            .flex_1()
            .gap(ui.s(2.))
            .overflow_y_scroll()
            .child(group("范围"))
            .child(filter_item(
                "hist-all".into(),
                "history",
                "全部记录".into(),
                total,
                HistoryFilter::All,
            ));
        for (id, glyph, status) in [
            ("hist-sent", "circle-check", Delivery::Sent),
            ("hist-draft", "history", Delivery::Draft),
            ("hist-copied", "copy", Delivery::Copied),
            ("hist-incomplete", "history", Delivery::Incomplete),
        ] {
            list = list.child(filter_item(
                id.into(),
                glyph,
                status.label().into(),
                hub.history
                    .iter()
                    .filter(|it| it.delivery == status)
                    .count(),
                HistoryFilter::Delivery(status),
            ));
        }
        list = list.child(group("按渠道筛选"));

        let channels = Self::history_channels(hub);
        let any_channel = !channels.is_empty();
        for (idx, (pid, pname, picon, count)) in channels.into_iter().enumerate() {
            let active = self.history_filter == HistoryFilter::Provider(pid.clone());
            let pid_click = pid.clone();
            list = list.child(
                ui.button(("hist-ch", idx), Variant::Ghost, Size::Medium)
                    .w_full()
                    .h(ui.ctrl_h(30., 13.))
                    .px(ui.s(8.))
                    .gap(ui.s(8.))
                    .rounded(ui.s(8.))
                    .accessibility_label(pname.clone())
                    .selected(active)
                    .aria_selected(active)
                    .text_color(if active { ui.text() } else { ui.subtle() })
                    .when(active, |b| b.bg(ui.role("sidebar-active")))
                    .on_click(cx.listener(move |v, _, _, cx| {
                        v.history_filter = HistoryFilter::Provider(pid_click.clone());
                        cx.notify();
                    }))
                    .child(render_provider_icon(ui, &picon, 15.))
                    .child(div().flex_1().min_w_0().truncate().child(pname))
                    .child(
                        div()
                            .text_size(ui.fs(11.))
                            .text_color(ui.role("text-tertiary"))
                            .child(format!("{count}")),
                    ),
            );
        }
        if !any_channel {
            list = list.child(
                div()
                    .px(ui.s(8.))
                    .text_size(ui.fs(12.))
                    .text_color(ui.subtle())
                    .child("完成听写后可按渠道筛选"),
            );
        }

        let footer_text = if s.history_enabled {
            format!("内存保留 · 最多 {} 条", s.history_limit)
        } else {
            "历史记录已关闭".to_string()
        };
        Self::sidebar_column(ui, width)
            .pb(ui.s(6.))
            .gap(ui.s(6.))
            .child(
                row()
                    .h(ui.ctrl_h(32., 14.))
                    .px(ui.s(8.))
                    .flex_shrink_0()
                    .font_weight(FontWeight::MEDIUM)
                    .text_size(ui.fs(14.))
                    .child("历史记录"),
            )
            .child(div().px(ui.s(4.)).child(ui.search_input(
                "sidebar-query",
                &self.query,
                "搜索历史",
            )))
            .child(list)
            .child(
                div()
                    .px(ui.s(8.))
                    .py(ui.s(4.))
                    .text_size(ui.fs(11.))
                    .text_color(ui.role("text-tertiary"))
                    .child(footer_text),
            )
    }

    fn settings_return_button(&self, ui: QTheme, cx: &Context<Self>) -> gpui_kit::base::Button {
        ui.button("back-to-app", Variant::Ghost, Size::Medium)
            .justify_start()
            .h(ui.ctrl_h(32., 13.))
            .px(ui.s(8.))
            .gap(ui.s(8.))
            .text_color(ui.subtle())
            .child(icon("arrow-left").size(ui.s(15.)))
            .child(self.settings_return_label())
            .on_click(cx.listener(|v, _, _, cx| v.leave_settings(cx)))
    }

    pub(super) fn settings_toolbar(&self, ui: QTheme, cx: &Context<Self>) -> Div {
        let active = self.page();
        let owner = cx.weak_entity();
        row()
            .px(ui.s(12.))
            .pb(ui.s(8.))
            .gap(ui.s(6.))
            .flex_wrap()
            .child(self.settings_return_button(ui, cx))
            .child(
                MenuButton::new("settings-section")
                    .ghost()
                    .label("设置目录")
                    .accessibility_label("切换设置页面")
                    .dropdown_caret(true)
                    .h(ui.ctrl_h(32., 13.))
                    .dropdown_menu(move |mut menu, _, _| {
                        for (i, (_, pages)) in SETTINGS_GROUPS.iter().enumerate() {
                            if i != 0 {
                                menu = menu.separator();
                            }
                            for &(_, page) in *pages {
                                let owner = owner.clone();
                                menu = menu.item(
                                    PopupMenuItem::new(page.info().1)
                                        .checked(page == active)
                                        .on_click(move |_, _, cx| {
                                            let _ = owner.update(cx, |v, cx| v.go(page, cx));
                                        }),
                                );
                            }
                        }
                        menu
                    }),
            )
    }

    /// 独立设置壳层的返回入口和设置目录。
    pub(super) fn settings_sidebar(
        &self,
        ui: QTheme,
        hub: &AppHub,
        width: f32,
        cx: &Context<Self>,
    ) -> Div {
        let has_update = hub.update_state.has_actionable_update();
        let nav = |id: &'static str, page: Page, dot: bool| {
            let (glyph, label) = page.info();
            let active = self.page() == page;
            self.sidebar_link(ui, id, page, cx)
                .justify_start()
                .child(icon(glyph).size(ui.s(15.)).text_color(if active {
                    ui.primary()
                } else {
                    ui.subtle()
                }))
                .child(label)
                .when(dot, |b| {
                    b.child(div().flex_1()).child(status_dot(ui.primary(), 6.))
                })
        };
        let group = |title: &'static str| {
            div()
                .flex_shrink_0()
                .h(ui.s(20.))
                .line_height(ui.s(20.))
                .px(ui.s(8.))
                .mt(ui.s(16.))
                .mb(ui.s(4.))
                .text_size(ui.fs(12.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(ui.role("text-tertiary"))
                .child(title)
        };
        let mut list = column()
            .id("settings-nav-links")
            .relative()
            .min_h_0()
            .flex_1()
            .gap(ui.s(2.))
            .overflow_y_scroll();
        for (label, pages) in SETTINGS_GROUPS {
            list = list.child(group(label));
            for &(id, page) in pages {
                list = list.child(nav(id, page, page == About && has_update));
            }
        }
        column()
            .w(px(width))
            .flex_shrink_0()
            .h_full()
            .pt(ui.s(6.))
            .pl(ui.s(8.))
            .pr(ui.s(10.))
            .pb(ui.s(8.))
            .gap(ui.s(6.))
            .child(self.settings_return_button(ui, cx))
            .child(list)
            .child(
                ui.nav_item(
                    "settings-about-dialog",
                    "info-circle",
                    "关于 OddlyVoice",
                    false,
                )
                .text_color(ui.subtle())
                .on_click(cx.listener(|v, _, w, cx| v.open_about(w, cx))),
            )
    }
}
