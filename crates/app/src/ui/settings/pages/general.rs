use super::{section, setting, title};
use crate::ui::settings::*;

impl SettingsView {
    pub(in crate::ui::settings) fn general(
        &self,
        ui: QTheme,
        hub: &AppHub,
        cx: &Context<Self>,
    ) -> Div {
        let s = &hub.snapshot_settings;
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
        column()
            .gap(ui.s(10.))
            .pt(ui.s(14.))
            .child(title(ui, "常规与输入"))
            .when(hub.hk.unavailable.load(std::sync::atomic::Ordering::Acquire),|el|el.child(div().text_color(ui.role("error")).child("听写服务已停止，请重启 OddlyVoice。")))
            .when(!hub.hooks_ready, |el|el.child(div().text_color(ui.role("error")).child("全局快捷键暂不可用，正在重试。")))
            .when(s.has_locked_secrets(),|el|el.child(div().text_color(ui.role("error")).child("部分密钥无法在此 Windows 账户解密，已保留原密文。请重新填写相应密钥。")))
            .child(setting(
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
            ))
            .child(setting(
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
            ))
            .child(self.switch(
                ui,
                "自启动后隐藏窗口",
                "开机自启时静默驻留系统托盘，不自动弹出主窗口。",
                s.autostart_hidden,
                |s, on| s.autostart_hidden = on,
            ))
            .child(section(ui, "输入行为"))
            .child(self.switch(
                ui,
                "边说边输入",
                "实时写入开始听写时的输入框。焦点变化后停止输入，完整文字保留在历史或草稿中。",
                s.streaming,
                |s, on| s.streaming = on,
            ))
            .child(self.switch(
                ui,
                "显示实时转写",
                "在录音浮窗中显示识别到的文字。",
                s.live_text,
                |s, on| s.live_text = on,
            ))
            .child(self.switch(
                ui,
                "去除标点符号",
                "",
                s.strip_punctuation,
                |s, on| s.strip_punctuation = on,
            ))
            .child(self.switch(
                ui,
                "强制粘贴",
                "即使没有检测到输入框，仍向前台应用发送粘贴指令。",
                s.force_paste_without_target,
                |s, on| s.force_paste_without_target = on,
            ))
            .child(section(ui, "运行与关于"))
            .child(setting(
                ui,
                "快捷键监听",
                "关闭主窗口后可通过托盘重新打开。",
                ui.button("general-pause", Variant::Outline, Size::Medium)
                    .child(if hub.paused { "恢复监听" } else { "暂停监听" })
                    .on_click(cx.listener(|v, _, _, cx| {
                        v.hub.update(cx, |h, cx| h.toggle_pause(cx))
                    })),
            ))
            .child(setting(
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
            ))
    }
}
