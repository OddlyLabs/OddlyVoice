use super::{note, section, setting, settings_group, title};
use crate::ui::settings::*;

impl SettingsView {
    pub(in crate::ui::settings) fn help(
        &self,
        ui: QTheme,
        hub: &AppHub,
        cx: &Context<Self>,
    ) -> Div {
        let link = |id, page: Page, label| {
            ui.button(id, Variant::Outline, Size::Medium)
                .child(icon(page.info().0).size(ui.s(14.)))
                .child(label)
                .on_click(cx.listener(move |v, _, _, cx| v.go(page, cx)))
        };
        column()
            .pt(ui.s(14.))
            .gap(ui.s(10.))
            .child(title(ui, "使用 OddlyVoice"))
            .child(note(ui, "配置语音插件后，就可以在草稿或其他应用中听写。"))
            .child(section(ui, "开始听写"))
            .child(settings_group(ui, [
                setting(ui, "接入语音插件", "在已安装插件中配置、测试和选用渠道。打开「添加插件」可导入本地文件、HTTPS 链接或订阅源。", link("help-goto-plugins", InstalledPlugins, "管理语音插件")),
                setting(ui, "在其他应用中输入", format!("把光标放到输入框中，长按 {} 说话，松开结束录音。按 Esc 可取消。", hub.snapshot_settings.hold_name()), link("help-goto-keys", Keys, "查看快捷键")),
            ]))
            .child(section(ui, "多渠道听写"))
            .child(settings_group(ui, [
                setting(ui, "自动上屏", "开启自动上屏即可用本地定稿。关闭时仍可查看推荐结果并按回车确认。也可以在定稿方式中选用模型。", link("help-goto-intelligence", Intelligence, "设置智能定稿")),
                setting(ui, "候选浮窗", "多渠道录音时默认显示紧凑胶囊，说完后展开候选列表。可在外观与主题中调整显示方式。", link("help-goto-appearance", Appearance, "调整外观")),
                setting(ui, "草稿与渠道对比", "在草稿底部可切换识别渠道。渠道对比会用同一段录音比较各插件的转写结果与耗时。", link("help-goto-compare", Compare, "打开渠道对比")),
            ]))
            .child(section(ui, "运行与更新"))
            .child(settings_group(ui, [
                setting(ui, "暂停监听与后台运行", "工作台左下角的状态卡可暂停全局监听。关闭窗口后，程序仍在系统托盘运行。", link("help-goto-workbench", Draft, "打开工作台")),
                setting(ui, "版本与更新", "查看当前版本、检查更新或打开项目仓库。", link("help-goto-about", About, "关于与检查更新")),
            ]))
    }
}
