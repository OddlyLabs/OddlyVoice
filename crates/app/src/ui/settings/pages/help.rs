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
                    "把光标放到输入框中，长按 {} 说话，松开结束录音。多渠道录音时默认显示紧凑胶囊，说完后展开候选列表。按 Esc 可取消。",
                    s.hold_name()
                ),
            ))
            .child(section(ui, "自动择优并填入"))
            .child(note(
                ui,
                "在「设置 → 智能定稿」选择「本地定稿（离线）」。多渠道结果有足够共识时直接填入输入框，无法确认时展开列表供你选择。已配置的 LLM 融合优先使用，可单独开启「自动写入」。",
            ))
            .child(section(ui, "整理听写草稿与渠道对比"))
            .child(note(
                ui,
                "在草稿底部可切换识别渠道。打开「插件管理 → 渠道对比」，可用同一段录音比较插件的结果和耗时。在「设置 → 外观与主题 → 候选浮窗」调整显示方式。",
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
