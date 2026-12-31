use super::{section, setting, settings_group, title};
use crate::settings::PunctuationMode;
use crate::ui::settings::*;
use oddly_platform as pf;

impl SettingsView {
    pub(in crate::ui::settings) fn general(
        &self,
        ui: QTheme,
        hub: &AppHub,
        cx: &Context<Self>,
    ) -> Div {
        let s = &hub.snapshot_settings;
        let punctuation = s.punctuation_mode();
        let startup_hint = match &hub.autostart_status {
            Ok(true) if s.autostart_hidden => "已注册，登录系统后静默启动并隐藏到系统托盘。",
            Ok(true) => "已注册，登录系统后启动当前版本的 OddlyVoice。",
            Ok(false) => "登录系统后启动 OddlyVoice。",
            Err(reason) => reason.as_str(),
        };
        let state = self.hub.clone();
        let theme_mode = match s.theme.as_str() {
            "dark" => "深色",
            "light" => "浅色",
            _ => "跟随系统",
        };
        let mut body =
            column()
                .gap(ui.s(10.))
                .pt(ui.s(14.))
                .child(title(ui, "常规与输入"))
                .when_some(hub.save_error, |el, err| {
                    el.child(setting(
                        ui,
                        "设置尚未写入磁盘",
                        err,
                        ui.button("retry-save", Variant::Outline, Size::Medium)
                            .child("重试保存")
                            .on_click(cx.listener(|v, _, _, cx| v.update(cx, |_| {}))),
                    ))
                })
                .when(
                    hub.hk
                        .unavailable
                        .load(std::sync::atomic::Ordering::Acquire),
                    |el| {
                        el.child(
                            div()
                                .text_color(ui.role("error"))
                                .child("听写服务已停止，请重启 OddlyVoice。"),
                        )
                    },
                )
                .when(!hub.hooks_ready, |el| {
                    el.child(
                        div()
                            .text_color(ui.role("error"))
                            .child("全局快捷键暂不可用，正在重试。"),
                    )
                })
                .when(s.has_locked_secrets(), |el| {
                    el.child(div().text_color(ui.role("error")).child(
                        "部分密钥无法在此 Windows 账户解密，已保留原密文。请重新填写相应密钥。",
                    ))
                })
                .child(settings_group(
                    ui,
                    [
                        setting(
                            ui,
                            "外观与主题",
                            format!(
                                "{} · {} · 缩放 {}% · 字号 {}px（{}）",
                                s.theme_family.label(),
                                theme_mode,
                                s.ui_scale,
                                s.font_size,
                                crate::fonts::font_display_name(&s.font_family)
                            ),
                            ui.button("open-appearance", Variant::Outline, Size::Medium)
                                .child("自定义主题")
                                .child(icon("chevron-right").size(ui.s(14.)))
                                .on_click(cx.listener(|v, _, _, cx| v.go(Appearance, cx))),
                        ),
                        setting(
                            ui,
                            "开机自启",
                            startup_hint.to_string(),
                            ui.switch(
                                "开机自启",
                                "开机自启",
                                SwitchSize::Medium,
                                hub.autostart_status == Ok(true),
                            )
                            .on_change(move |checked, _, _, cx| {
                                state.update(cx, |hub, cx| hub.change_autostart(checked, cx))
                            }),
                        ),
                        self.switch(
                            ui,
                            "自启动后隐藏窗口",
                            "开机自启时静默驻留系统托盘，不自动弹出主窗口。",
                            s.autostart_hidden,
                            |s, on| s.autostart_hidden = on,
                        ),
                    ],
                ));

        if hub.shortcuts_status.supported {
            let desktop_active =
                matches!(hub.shortcuts_status.desktop, Ok(pf::ShortcutState::Active));
            let desktop_hint = match &hub.shortcuts_status.desktop {
                Ok(pf::ShortcutState::Active) => {
                    "已在桌面创建快捷方式，双击图标即可打开 OddlyVoice。"
                }
                Ok(pf::ShortcutState::Stale(_)) => {
                    "桌面快捷方式未指向当前程序，打开开关可更新为当前路径。"
                }
                Ok(pf::ShortcutState::Missing) => {
                    "在桌面创建 OddlyVoice 快捷方式，方便随时找到并打开（单文件便携版同样适用）。"
                }
                Err(reason) => reason.as_str(),
            };
            let start_menu_active = matches!(
                hub.shortcuts_status.start_menu,
                Ok(pf::ShortcutState::Active)
            );
            let start_menu_hint = match &hub.shortcuts_status.start_menu {
                Ok(pf::ShortcutState::Active) => {
                    "已添加到「开始菜单 → 所有应用」，按 Win 键搜索 OddlyVoice 即可打开；点「固定到开始菜单」可在资源管理器选中并右键固定。"
                }
                Ok(pf::ShortcutState::Stale(_)) => {
                    "开始菜单快捷方式未指向当前程序，打开开关可更新为当前路径。"
                }
                Ok(pf::ShortcutState::Missing) => {
                    "添加到「开始菜单 → 所有应用」，支持 Win 键搜索；点「固定到开始菜单」可快速定位并右键固定到开始屏幕。"
                }
                Err(reason) => reason.as_str(),
            };
            let desktop_state = self.hub.clone();
            let start_menu_state = self.hub.clone();
            body = body
                .child(section(ui, "桌面与开始菜单"))
                .child(settings_group(
                    ui,
                    [
                        setting(
                            ui,
                            "桌面快捷方式",
                            desktop_hint.to_string(),
                            ui.switch(
                                "桌面快捷方式",
                                "桌面快捷方式",
                                SwitchSize::Medium,
                                desktop_active,
                            )
                            .on_change(move |checked, _, _, cx| {
                                desktop_state
                                    .update(cx, |hub, cx| hub.change_desktop_shortcut(checked, cx))
                            }),
                        ),
                        setting(
                            ui,
                            "开始菜单入口",
                            start_menu_hint.to_string(),
                            row()
                                .gap(ui.s(8.))
                                .items_center()
                                .child(
                                    ui.button("pin-start-menu", Variant::Outline, Size::Small)
                                        .h(ui.ctrl_h(28., 13.))
                                        .rounded(ui.s(8.))
                                        .child("固定到开始菜单")
                                        .on_click(cx.listener(|v, _, _, cx| {
                                            v.hub.update(cx, |h, cx| h.pin_to_start_menu(cx))
                                        })),
                                )
                                .child(
                                    ui.switch(
                                        "开始菜单入口",
                                        "开始菜单入口",
                                        SwitchSize::Medium,
                                        start_menu_active,
                                    )
                                    .on_change(
                                        move |checked, _, _, cx| {
                                            start_menu_state.update(cx, |hub, cx| {
                                                hub.change_start_menu_shortcut(checked, cx)
                                            })
                                        },
                                    ),
                                ),
                        ),
                    ],
                ));
        }

        body.child(section(ui, "输入行为"))
            .child(settings_group(ui, [
            self.switch(
                ui,
                "边说边输入",
                "实时写入开始听写时的输入框。焦点变化后停止输入，完整文字保留在历史或草稿中。",
                s.streaming,
                |s, on| s.streaming = on,
            ),
            self.switch(
                ui,
                "显示实时转写",
                "在录音浮窗中显示识别到的文字。",
                s.live_text,
                |s, on| s.live_text = on,
            ),
            setting(
                ui,
                "标点符号",
                "智能标点会根据光标附近的文字调整听写末尾。句尾或无法读取上下文时保留原样。",
                self.choose(
                    ui,
                    "punctuation-mode",
                    punctuation.label(),
                    punctuation,
                    [
                        PunctuationMode::Preserve,
                        PunctuationMode::Smart,
                        PunctuationMode::Strip,
                    ]
                    .into_iter()
                    .map(|mode| (mode, mode.label().into()))
                    .collect(),
                    Settings::set_punctuation_mode,
                ),
            ),
            self.switch(
                ui,
                "强制粘贴",
                "即使没有检测到输入框，仍向前台应用发送粘贴指令。",
                s.force_paste_without_target,
                |s, on| s.force_paste_without_target = on,
            ),
            ]))
            .child(section(ui, "运行与关于"))
            .child(settings_group(ui, [
            setting(
                ui,
                "快捷键监听",
                "关闭主窗口后可通过托盘重新打开。",
                ui.button("general-pause", Variant::Outline, Size::Medium)
                    .child(if hub.paused {
                        "恢复监听"
                    } else {
                        "暂停监听"
                    })
                    .on_click(
                        cx.listener(|v, _, _, cx| v.hub.update(cx, |h, cx| h.toggle_pause(cx))),
                    ),
            ),
            setting(
                ui,
                "关于与更新",
                format!(
                    "当前版本 v{} · 查看开源仓库地址、检查更新与许可声明。",
                    updater::current_version()
                ),
                ui.button("open-about", Variant::Ghost, Size::Medium)
                    .child("关于与更新")
                    .child(icon("chevron-right").size(ui.s(14.)))
                    .on_click(cx.listener(|v, _, _, cx| v.go(About, cx))),
            ),
            ]))
    }
}
