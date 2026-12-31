use super::{note, section, setting, settings_group, title};
use crate::ui::settings::*;

impl SettingsView {
    pub(in crate::ui::settings) fn keys(
        &self,
        ui: QTheme,
        hub: &AppHub,
        cx: &Context<Self>,
    ) -> Div {
        let s = &hub.snapshot_settings;
        let elapsed = hub.anim_start.elapsed().as_secs_f32();
        let reduce = cx.reduce_motion();
        let recorder = |id: &'static str, hold: bool| {
            let recording = hub.recording_mode == Some(hold);
            ui.button(
                id,
                if recording {
                    Variant::Primary
                } else {
                    Variant::Outline
                },
                Size::Small,
            )
            .h(ui.ctrl_h(28., 13.))
            .rounded(ui.s(8.))
            .when(recording, |b| {
                b.child(motion::qoder_pulse_dot(
                    ui.role("action-text"),
                    6.0,
                    true,
                    elapsed,
                    reduce,
                ))
            })
            .child(if recording {
                "按下组合键，Esc 取消"
            } else {
                "录制快捷键"
            })
            .on_click(cx.listener(move |v, _, _, cx| {
                v.hub.update(cx, |h, cx| h.start_record_shortcut(hold, cx))
            }))
        };
        let choices = oddly_platform::hold_keys()
            .iter()
            .map(|k| (k.id.to_owned(), k.name.to_owned()))
            .collect();
        let body = column()
            .gap(ui.s(10.))
            .pt(ui.s(14.))
            .child(title(ui, "全局快捷键"))
            .child(note(
                ui,
                "在任意输入框中使用。录制时可按修饰键组合、功能键或鼠标中键和侧键。",
            ))
            .child(settings_group(
                ui,
                [
                    setting(
                        ui,
                        "长按说话",
                        "按住说话，松开结束。",
                        row()
                            .gap(ui.s(8.))
                            .child(self.choose(
                                ui,
                                "hold-key",
                                s.hold_name(),
                                s.hold_key.clone(),
                                choices,
                                |s, key| {
                                    s.hold_key = key;
                                    s.hold_combo = None;
                                },
                            ))
                            .child(recorder("custom-hold", true)),
                    ),
                    setting(
                        ui,
                        "点按切换",
                        "点按开始，再次点按结束。",
                        row()
                            .gap(ui.s(8.))
                            .child(note(
                                ui,
                                s.tap_shortcut
                                    .as_ref()
                                    .map(|t| t.title())
                                    .unwrap_or_else(|| "未设置".into()),
                            ))
                            .child(recorder("custom-tap", false))
                            .when(s.tap_shortcut.is_some(), |r| {
                                r.child(ui.icon_button("clear-tap", "x", "停用点按").on_click(
                                    cx.listener(|v, _, _, cx| {
                                        v.update(cx, |s| s.tap_shortcut = None)
                                    }),
                                ))
                            }),
                    ),
                ],
            ))
            .child(section(ui, "自动停止"));
        let mut automatic = vec![self.switch(
            ui,
            "静音时结束录音",
            "适用于点按和面板听写。",
            s.silence_stop,
            |s, on| s.silence_stop = on,
        )];
        if s.silence_stop {
            automatic.push(setting(
                ui,
                "静音时长",
                "",
                self.choose(
                    ui,
                    "silence",
                    format!("{} 秒", s.silence),
                    s.silence,
                    (2..=10)
                        .map(|i| {
                            let v = i as f64 / 2.;
                            (v, format!("{v} 秒"))
                        })
                        .collect(),
                    |s, v| s.silence = v,
                ),
            ));
        }
        body.child(settings_group(ui, automatic)).child(section(ui, "候选面板")).child(note(
            ui,
            format!(
                "当前多渠道模式为「{}」。面板展开后可用 ↑ ↓ 选择、Enter 确认，或按数字键 1–9 直接选择。按 Tab 查看历史，按 Esc 取消。",
                s.pick_mode.label()
            ),
        ))
    }
}
