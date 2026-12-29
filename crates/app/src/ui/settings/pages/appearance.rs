use super::{note, section, setting, title};
use crate::ui::settings::*;
use gpui_kit::component::tooltip::Tooltip;

impl SettingsView {
    pub(in crate::ui::settings) fn appearance(
        &self,
        ui: QTheme,
        hub: &AppHub,
        cx: &Context<Self>,
    ) -> Div {
        let s = &hub.snapshot_settings;
        let is_dark = ui.is_dark();
        let mode_label = match s.theme.as_str() {
            "dark" => "深色",
            "light" => "浅色",
            _ => "跟随系统",
        };
        let mode_opts: Vec<(String, String)> =
            [("system", "跟随系统"), ("light", "浅色"), ("dark", "深色")]
                .into_iter()
                .map(|(k, v)| (k.into(), v.into()))
                .collect();

        let theme_card = |family: ThemeFamily| {
            let selected = s.theme_family == family;
            let palette = QTheme::native(family.palette_id(is_dark)).unwrap();
            let top = palette.role("window-top").blend(palette.role("shell"));
            let bottom = palette.role("window-bottom").blend(palette.role("shell"));
            let preview_bg = linear_gradient(
                180.,
                linear_color_stop(top, 0.),
                linear_color_stop(bottom, 1.),
            );
            let primary = palette.primary();
            let line_muted = palette.role("border-secondary");
            let content_bg = palette.surface();
            let content_border = palette.border();
            let id = match family {
                ThemeFamily::Forest => "theme-forest",
                ThemeFamily::Mint => "theme-mint",
                ThemeFamily::Bee => "theme-bee",
                ThemeFamily::Parchment => "theme-parchment",
            };
            let mini_window = div()
                .relative()
                .w_full()
                .h(ui.s(88.))
                .rounded(ui.s(8.))
                .overflow_hidden()
                .bg(preview_bg)
                .border_1()
                .border_color(if selected { ui.primary() } else { ui.border() })
                .child(
                    column()
                        .absolute()
                        .left(ui.s(8.))
                        .top(ui.s(14.))
                        .bottom(ui.s(10.))
                        .w(ui.s(7.))
                        .justify_between()
                        .child(
                            div()
                                .w_full()
                                .h(ui.s(22.))
                                .rounded(ui.s(3.))
                                .bg(content_bg)
                                .border_1()
                                .border_color(content_border),
                        )
                        .child(
                            div()
                                .w_full()
                                .h(ui.s(12.))
                                .rounded(ui.s(3.))
                                .bg(content_bg)
                                .border_1()
                                .border_color(content_border),
                        ),
                )
                .child(
                    div()
                        .absolute()
                        .left(ui.s(22.))
                        .top(ui.s(15.))
                        .h(ui.s(5.))
                        .w(ui.s(64.))
                        .rounded_full()
                        .bg(primary),
                )
                .child(
                    div()
                        .absolute()
                        .left(ui.s(22.))
                        .top(ui.s(25.))
                        .h(ui.s(4.))
                        .w(ui.s(46.))
                        .rounded_full()
                        .bg(line_muted),
                )
                .child(
                    column()
                        .absolute()
                        .left(ui.s(22.))
                        .right(ui.s(10.))
                        .bottom_0()
                        .h(ui.s(50.))
                        .rounded_tl(ui.s(7.))
                        .rounded_tr(ui.s(7.))
                        .bg(content_bg)
                        .border_t_1()
                        .border_l_1()
                        .border_r_1()
                        .border_color(content_border)
                        .p(ui.s(8.))
                        .gap(ui.s(5.))
                        .child(div().h(ui.s(5.)).w(ui.s(72.)).rounded_full().bg(primary))
                        .child(div().h(ui.s(4.)).w(ui.s(52.)).rounded_full().bg(line_muted))
                        .child(div().h(ui.s(4.)).w(ui.s(36.)).rounded_full().bg(line_muted)),
                )
                .when(selected, |el| {
                    el.child(
                        row()
                            .absolute()
                            .right(ui.s(8.))
                            .top(ui.s(8.))
                            .size(ui.s(18.))
                            .rounded_full()
                            .justify_center()
                            .bg(ui.primary())
                            .text_color(ui.role("action-text"))
                            .child(icon("check").size(ui.s(11.))),
                    )
                });

            ui.button(id, Variant::Ghost, Size::Medium)
                .flex_1()
                .min_w_0()
                .h_auto()
                .p(ui.s(10.))
                .flex_col()
                .items_start()
                .gap(ui.s(8.))
                .rounded(ui.s(10.))
                .border_1()
                .border_color(if selected { ui.primary() } else { ui.border() })
                .bg(if selected {
                    ui.role("primary-bg")
                } else {
                    ui.surface()
                })
                .accessibility_label(family.label())
                .selected(selected)
                .aria_selected(selected)
                .on_click(cx.listener(move |v, _, _, cx| v.update(cx, |s| s.theme_family = family)))
                .child(mini_window)
                .child(
                    row()
                        .w_full()
                        .gap(ui.s(6.))
                        .justify_between()
                        .child(
                            column()
                                .min_w_0()
                                .gap(px(1.))
                                .child(
                                    div()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(ui.text())
                                        .child(family.label()),
                                )
                                .child(
                                    div()
                                        .text_size(ui.fs(11.))
                                        .text_color(ui.subtle())
                                        .truncate()
                                        .child(family.desc()),
                                ),
                        )
                        .child(
                            row()
                                .gap(ui.s(3.))
                                .flex_shrink_0()
                                .child(div().size(ui.s(10.)).rounded_full().bg(palette.primary()))
                                .child(
                                    div()
                                        .size(ui.s(10.))
                                        .rounded_full()
                                        .bg(palette.role("shell"))
                                        .border_1()
                                        .border_color(ui.border()),
                                ),
                        ),
                )
        };

        let row_top = row()
            .w_full()
            .gap(ui.s(12.))
            .child(theme_card(ThemeFamily::Forest))
            .child(theme_card(ThemeFamily::Mint));
        let row_bottom = row()
            .w_full()
            .gap(ui.s(12.))
            .child(theme_card(ThemeFamily::Bee))
            .child(theme_card(ThemeFamily::Parchment));

        let dock_mode_opts = vec![
            (DockAppearance::App, DockAppearance::App.label().to_string()),
            (
                DockAppearance::Light,
                DockAppearance::Light.label().to_string(),
            ),
            (
                DockAppearance::Dark,
                DockAppearance::Dark.label().to_string(),
            ),
        ];

        let dock_opacity_opts: Vec<(u8, String)> = [45u8, 60, 72, 82, 92, 100]
            .into_iter()
            .map(|v| {
                let tag = match v {
                    45 => "45%（极透）",
                    60 => "60%（通透）",
                    72 => "72%（轻透）",
                    82 => "82%（推荐）",
                    92 => "92%（微透）",
                    _ => "100%（实色）",
                };
                (v, tag.to_string())
            })
            .collect();
        let opacity_label = dock_opacity_opts
            .iter()
            .find(|(v, _)| *v == s.dock_opacity)
            .map(|(_, l)| l.clone())
            .unwrap_or_else(|| format!("{}%", s.dock_opacity));

        let scale_opts: Vec<(u8, String)> = [85u8, 90, 95, 100, 110, 120, 135, 150]
            .into_iter()
            .map(|v| {
                let tag = match v {
                    85 => "85%（紧凑）".to_string(),
                    100 => "100%（默认）".to_string(),
                    120 => "120%（舒适）".to_string(),
                    150 => "150%（大屏）".to_string(),
                    _ => format!("{v}%"),
                };
                (v, tag)
            })
            .collect();
        let scale_label = format!("{}%", s.ui_scale);

        let font_size_opts: Vec<(u8, String)> = [11u8, 12, 13, 14, 15, 16, 18, 20]
            .into_iter()
            .map(|v| {
                let tag = match v {
                    11 => "11px（极小）".to_string(),
                    12 => "12px（紧凑）".to_string(),
                    13 => "13px（默认）".to_string(),
                    14 => "14px（舒适）".to_string(),
                    16 => "16px（大号）".to_string(),
                    18 => "18px（特大）".to_string(),
                    20 => "20px（超大）".to_string(),
                    _ => format!("{v}px"),
                };
                (v, tag)
            })
            .collect();
        let font_size_label = format!("{}px", s.font_size);

        // 全程查内存缓存，零磁盘 stat、零系统字库枚举
        let active_font_name = crate::fonts::font_display_name(&s.font_family);
        let active_font_ready = hub.is_font_pack_available(&s.font_family);

        let mut font_card = ui.card().child(
            ui.table_header()
                .child(div().flex_1().child("界面字体"))
                .child("状态")
                .child(div().w(ui.s(156.)).text_right().child("操作")),
        );

        let sys_active = s.font_family == "system" || !active_font_ready;
        font_card = font_card.child(
            ui.table_row()
                .min_h(ui.s(54.))
                .py(ui.s(8.))
                .child(
                    column()
                        .flex_1()
                        .min_w_0()
                        .gap(ui.s(2.))
                        .child(
                            row()
                                .gap(ui.s(6.))
                                .child(div().font_weight(FontWeight::MEDIUM).child("系统默认字体"))
                                .child(ui.badge("免下载", Tone::Neutral)),
                        )
                        .child(note(
                            ui,
                            if cfg!(windows) {
                                "使用 Windows 默认 Microsoft YaHei UI，零额外体积开销"
                            } else {
                                "使用系统默认界面字体，零额外体积开销"
                            },
                        )),
                )
                .child(ui.badge(
                    if sys_active { "使用中" } else { "可用" },
                    if sys_active {
                        Tone::Success
                    } else {
                        Tone::Neutral
                    },
                ))
                .child(
                    row().w(ui.s(156.)).justify_end().child(
                        ui.button(
                            "use-font-system",
                            if sys_active {
                                Variant::Secondary
                            } else {
                                Variant::Outline
                            },
                            Size::Small,
                        )
                        .when(sys_active, |b| b.child(icon("check").size(ui.s(12.))))
                        .child(if sys_active { "使用中" } else { "选用" })
                        .on_click(cx.listener(|v, _, _, cx| {
                            v.hub.update(cx, |h, cx| h.select_font("system", cx));
                        })),
                    ),
                ),
        );

        for (idx, pack) in crate::fonts::FONT_PACKS.iter().enumerate() {
            let pid = pack.id;
            let (downloaded, system_installed) = hub.font_pack_status(pid);
            let available = downloaded || system_installed;
            let active = s.font_family == pid && available;
            let dl_state = hub.font_downloads.get(pid);
            let is_downloading = matches!(
                dl_state,
                Some(crate::fonts::FontDownloadState::Downloading { .. })
            );

            let status_badge = match dl_state {
                Some(crate::fonts::FontDownloadState::Downloading { progress, .. }) => {
                    ui.badge(format!("下载中 {:.0}%", progress * 100.0), Tone::Info)
                }
                Some(crate::fonts::FontDownloadState::Error(_)) => {
                    ui.badge("下载失败", Tone::Danger)
                }
                _ if active => ui.badge("使用中", Tone::Success),
                _ if downloaded => ui.badge("已下载", Tone::Success),
                _ if system_installed => ui.badge("系统已安装", Tone::Info),
                _ => ui.badge(pack.size_hint, Tone::Neutral),
            };

            let sub_note = match dl_state {
                Some(crate::fonts::FontDownloadState::Downloading { detail, .. }) => {
                    note(ui, detail.clone()).text_color(ui.primary())
                }
                Some(crate::fonts::FontDownloadState::Error(err)) => {
                    note(ui, format!("下载失败：{err}")).text_color(ui.role("error"))
                }
                _ => note(ui, format!("{} · {}", pack.vendor_desc, pack.weights_hint)),
            };

            let mut actions = row().w(ui.s(156.)).justify_end().gap(ui.s(6.));
            if downloaded && !is_downloading {
                actions = actions.child(
                    ui.icon_button(("font-del", idx), "trash", "删除本地字体包")
                        .on_click(cx.listener(move |v, _, _, cx| {
                            v.hub.update(cx, |h, cx| h.remove_font_pack(pid, cx));
                        })),
                );
            }
            if available {
                actions = actions.child(
                    ui.button(
                        ("font-use", idx),
                        if active {
                            Variant::Secondary
                        } else {
                            Variant::Outline
                        },
                        Size::Small,
                    )
                    .disabled(is_downloading)
                    .when(active, |b| b.child(icon("check").size(ui.s(12.))))
                    .child(if active { "使用中" } else { "选用" })
                    .on_click(cx.listener(move |v, _, _, cx| {
                        v.hub.update(cx, |h, cx| h.select_font(pid, cx));
                    })),
                );
            } else {
                actions = actions.child(
                    ui.button(
                        ("font-dl", idx),
                        if is_downloading {
                            Variant::Secondary
                        } else {
                            Variant::Primary
                        },
                        Size::Small,
                    )
                    .disabled(is_downloading)
                    .when(!is_downloading, |b| {
                        b.child(icon("download").size(ui.s(12.)))
                    })
                    .child(if is_downloading {
                        "下载中…"
                    } else {
                        "下载并启用"
                    })
                    .on_click(cx.listener(move |v, _, _, cx| {
                        v.hub
                            .update(cx, |h, cx| h.download_font_pack(pid.into(), cx));
                    })),
                );
            }

            font_card = font_card.child(
                ui.table_row()
                    .min_h(ui.s(58.))
                    .py(ui.s(8.))
                    .child(
                        column()
                            .flex_1()
                            .min_w_0()
                            .gap(ui.s(2.))
                            .child(
                                div()
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(pack.display_name),
                            )
                            .child(sub_note.truncate()),
                    )
                    .child(status_badge)
                    .child(actions),
            );
        }

        column()
            .gap(ui.s(12.))
            .pt(ui.s(14.))
            .child(title(ui, "外观与主题"))
            .child(note(
                ui,
                "采用 Qoder 设计体系的 4 套独立配色主题，默认使用系统字体保持极简体积，并支持按需下载 MiSans、HarmonyOS Sans 与 OPPO Sans。",
            ))
            .child(setting(
                ui,
                "色彩模式",
                "选择亮色、暗色或跟随系统外观自动切换。",
                row()
                    .gap(ui.s(8.))
                    .child(self.choose(
                        ui,
                        "theme-select",
                        mode_label,
                        s.theme.clone(),
                        mode_opts,
                        |s, v| s.theme = v,
                    ))
                    .child(
                        ui.icon_button("theme-cycle", "refresh", "切换下一套主题")
                            .on_click(cx.listener(|v, _, _, cx| {
                                let idx = ThemeFamily::ALL
                                    .iter()
                                    .position(|f| {
                                        *f == v.hub.read(cx).snapshot_settings.theme_family
                                    })
                                    .unwrap_or(0);
                                let next = ThemeFamily::ALL[(idx + 1) % ThemeFamily::ALL.len()];
                                v.update(cx, |s| s.theme_family = next);
                            })),
                    ),
            ))
            .child(section(ui, "主题风格"))
            .child(
                column()
                    .w_full()
                    .gap(ui.s(12.))
                    .child(row_top)
                    .child(row_bottom),
            )
            .child(self.candidate_overlay_preferences(ui, s, cx))
            .child(section(ui, "字体与缩放"))
            .child(font_card)
            .child(setting(
                ui,
                "界面缩放",
                "同步缩放主窗口、设置面板与语音候选浮窗；支持 Ctrl + / Ctrl - / Ctrl 0 快捷调节。",
                row()
                    .gap(ui.s(6.))
                    .child(
                        ui.button("scale-dec", Variant::Outline, Size::Small)
                            .px(ui.s(8.))
                            .disabled(s.ui_scale <= 80)
                            .accessibility_label("缩小界面 5%")
                            .tooltip(|w, cx| Tooltip::new("缩小界面 (Ctrl -)").build(w, cx))
                            .child("−")
                            .on_click(cx.listener(|v, _, _, cx| v.adjust_ui_scale(-5, cx))),
                    )
                    .child(self.choose(
                        ui,
                        "ui-scale-select",
                        scale_label,
                        s.ui_scale,
                        scale_opts,
                        |s, v| s.ui_scale = v,
                    ))
                    .child(
                        ui.button("scale-inc", Variant::Outline, Size::Small)
                            .px(ui.s(8.))
                            .disabled(s.ui_scale >= 150)
                            .accessibility_label("放大界面 5%")
                            .tooltip(|w, cx| Tooltip::new("放大界面 (Ctrl +)").build(w, cx))
                            .child("+")
                            .on_click(cx.listener(|v, _, _, cx| v.adjust_ui_scale(5, cx))),
                    )
                    .when(s.ui_scale != 100, |r| {
                        r.child(
                            ui.button("scale-reset", Variant::Ghost, Size::Small)
                                .child("重置")
                                .on_click(cx.listener(|v, _, _, cx| v.reset_ui_scale(cx))),
                        )
                    }),
            ))
            .child(setting(
                ui,
                "字体大小",
                "独立调节文字基础字号（11px–20px，默认 13px），实时生效于主界面与候选浮窗。",
                row()
                    .gap(ui.s(6.))
                    .child(
                        ui.button("font-dec", Variant::Outline, Size::Small)
                            .px(ui.s(8.))
                            .disabled(s.font_size <= 11)
                            .accessibility_label("减小字号 1px")
                            .tooltip(|w, cx| Tooltip::new("减小字号").build(w, cx))
                            .child("A−")
                            .on_click(cx.listener(|v, _, _, cx| v.adjust_font_size(-1, cx))),
                    )
                    .child(self.choose(
                        ui,
                        "font-size-select",
                        font_size_label,
                        s.font_size,
                        font_size_opts,
                        |s, v| s.font_size = v,
                    ))
                    .child(
                        ui.button("font-inc", Variant::Outline, Size::Small)
                            .px(ui.s(8.))
                            .disabled(s.font_size >= 20)
                            .accessibility_label("增大字号 1px")
                            .tooltip(|w, cx| Tooltip::new("增大字号").build(w, cx))
                            .child("A+")
                            .on_click(cx.listener(|v, _, _, cx| v.adjust_font_size(1, cx))),
                    )
                    .when(s.font_size != 13, |r| {
                        r.child(
                            ui.button("font-reset", Variant::Ghost, Size::Small)
                                .child("重置")
                                .on_click(cx.listener(|v, _, _, cx| {
                                    v.update(cx, |s| s.font_size = 13);
                                    v.toast("字体大小已重置为 13px", cx);
                                })),
                        )
                    }),
            ))
            .child(
                ui.card()
                    .p(ui.s(14.))
                    .gap(ui.s(6.))
                    .child(
                        row()
                            .gap(ui.s(8.))
                            .child(
                                div()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_size(ui.fs(14.))
                                    .child("排版与字号实时预览"),
                            )
                            .child(ui.badge(
                                format!(
                                    "{} · {}% · {}px",
                                    if active_font_ready {
                                        active_font_name
                                    } else {
                                        "系统字体"
                                    },
                                    s.ui_scale,
                                    s.font_size
                                ),
                                Tone::Accent,
                            )),
                    )
                    .child(
                        div()
                            .text_size(ui.fs(13.))
                            .line_height(ui.fs(21.))
                            .text_color(ui.text())
                            .child("OddlyVoice 语音输入 0123456789 — 清晰自然的中英文混排，长按即可流畅听写与多渠道对比定稿。"),
                    )
                    .child(note(
                        ui,
                        "字体按需下载至本地数据目录并即时热加载生效，无需重启应用，可随时删除释放空间。",
                    )),
            )
            .child(section(ui, "悬浮导航栏"))
            .child(self.switch(
                ui,
                "合并悬浮栏",
                "开启后将顶部导航与底部控制合并为单个悬浮胶囊；关闭为上下分体双胶囊。",
                s.dock_joined,
                |s, on| s.dock_joined = on,
            ))
            .child(setting(
                ui,
                "悬浮栏材质",
                "独立调整左侧悬浮胶囊的明暗外观。",
                self.choose(
                    ui,
                    "dock-appearance",
                    s.dock_appearance.label(),
                    s.dock_appearance,
                    dock_mode_opts,
                    |s, v| s.dock_appearance = v,
                ),
            ))
            .child(setting(
                ui,
                "悬浮栏透明度",
                "调节左侧悬浮胶囊的半透明程度，透出底部窗口色调。",
                self.choose(
                    ui,
                    "dock-opacity",
                    opacity_label,
                    s.dock_opacity,
                    dock_opacity_opts,
                    |s, v| s.dock_opacity = v,
                ),
            ))
    }

    fn candidate_overlay_preferences(&self, ui: QTheme, s: &Settings, cx: &Context<Self>) -> Div {
        column()
            .gap(ui.s(10.))
            .child(section(ui, "候选浮窗"))
            .child(setting(
                ui,
                "多渠道交互模式",
                s.pick_mode.desc(),
                self.choose(
                    ui,
                    "pick-mode",
                    s.pick_mode.label(),
                    s.pick_mode,
                    PickMode::ALL
                        .into_iter()
                        .map(|m| (m, m.label().into()))
                        .collect(),
                    |s, v| {
                        s.pick_mode = v;
                        s.pick_compact_while_recording = v != PickMode::Expanded;
                    },
                ),
            ))
            .child(setting(
                ui,
                "自动择优并填入",
                auto_insert_hint(s),
                ui.button("pick-intelligence", Variant::Outline, Size::Medium)
                    .child("智能定稿")
                    .on_click(cx.listener(|v, _, _, cx| v.go(Intelligence, cx))),
            ))
            .child(setting(
                ui,
                "浮窗收起位置",
                "收起候选浮窗后停靠在屏幕顶部或底部。",
                self.choose(
                    ui,
                    "pick-dock-edge",
                    s.pick_dock_edge.label(),
                    s.pick_dock_edge,
                    [PickDockEdge::Bottom, PickDockEdge::Top]
                        .into_iter()
                        .map(|edge| (edge, edge.label().into()))
                        .collect(),
                    |s, v| s.pick_dock_edge = v,
                ),
            ))
            .child(self.switch(
                ui,
                "点击选项框外自动关闭",
                "录音结束后，点击候选选项框外部区域自动关闭弹窗。",
                s.pick_click_outside_close,
                |s, on| s.pick_click_outside_close = on,
            ))
            .child(self.switch(
                ui,
                "按选用次数排序",
                "多渠道候选结果会优先显示常选渠道。关闭后恢复原顺序，暂停计数并保留已有记录。",
                s.auto_sort_channels,
                |s, on| s.auto_sort_channels = on,
            ))
    }
}

fn auto_insert_hint(s: &Settings) -> &'static str {
    if s.llm.is_configured() {
        if s.llm.auto_insert {
            "当前使用 LLM 融合，定稿后直接填入输入框。"
        } else {
            "当前使用 LLM 融合，需手动确认。可在智能定稿中开启「自动写入」。"
        }
    } else if s.jev.is_active() {
        "已开启。择优后直接填入输入框，把握不足时展开候选列表。"
    } else if s.jev.mode != oddly_core::jev::JevMode::Off {
        "请在智能定稿中完成优选服务配置，或改用本地定稿。"
    } else {
        "当前需手选。可在智能定稿中开启本地定稿，自动填入有把握的结果。"
    }
}
