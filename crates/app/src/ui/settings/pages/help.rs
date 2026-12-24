use super::{note, section, title};
use crate::ui::settings::*;

impl SettingsView {
    pub(in crate::ui::settings) fn help(
        &self,
        ui: QTheme,
        hub: &AppHub,
        cx: &Context<Self>,
    ) -> Div {
        let s = &hub.snapshot_settings;
        column()
            .pt(ui.s(14.))
            .gap(ui.s(12.))
            .child(title(ui, "使用 OddlyVoice"))
            .child(section(ui, "接入语音插件"))
            .child(note(
                ui,
                "打开「插件管理 → 已安装插件」配置、测试和选用语音插件，Windows 系统语音也在这里管理。通过「添加插件」可导入本地文件、HTTPS 链接或订阅源。",
            ))
            .child(section(ui, "在其他应用中输入"))
            .child(note(
                ui,
                format!(
                    "把光标放到任意输入框中，长按 {} 说话，松开后自动上屏。在多渠道模式下默认启用「按住悬停 · 松手即选」：浮窗会在鼠标旁定住展开，移动鼠标至最优候选后松手即自动上屏。按 Esc 可随时取消。",
                    s.hold_name()
                ),
            ))
            .child(section(ui, "整理听写草稿与渠道对比"))
            .child(note(
                ui,
                "在草稿底部可切换识别渠道。打开「插件管理 → 渠道对比」，可用同一段录音比较插件的结果和耗时。到「候选浮窗」可以调整结果的显示和选择方式。",
            ))
            .child(section(ui, "暂停监听与更新"))
            .child(note(
                ui,
                "点击左下方的状态卡可随时暂停全局监听；关闭窗口后程序常驻系统托盘。点击顶部「帮助 → 关于」可查看开源仓库并检查更新。",
            ))
            .child(
                row()
                    .pt(ui.s(8.))
                    .gap(ui.s(8.))
                    .flex_wrap()
                    .child(
                        ui.button("help-goto-about", Variant::Outline, Size::Medium)
                            .child(icon("info-circle").size(ui.s(14.)))
                            .child("关于与检查更新")
                            .on_click(cx.listener(|v, _, _, cx| v.go(About, cx))),
                    )
                    .child(
                        ui.button("help-goto-plugins", Variant::Ghost, Size::Medium)
                            .child(icon("puzzle").size(ui.s(14.)))
                            .child("管理语音插件")
                            .on_click(cx.listener(|v, _, _, cx| v.go(InstalledPlugins, cx))),
                    ),
            )
    }
}
