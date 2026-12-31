use super::{error_banner, section, setting, settings_group, title};
use crate::sound;
use crate::ui::settings::*;

impl SettingsView {
    pub(in crate::ui::settings) fn audio(
        &self,
        ui: QTheme,
        hub: &AppHub,
        cx: &Context<Self>,
    ) -> Div {
        let s = &hub.snapshot_settings;
        let mut choices = vec![(String::new(), "系统默认".into())];
        choices.extend(hub.microphones.iter().map(|m| (m.clone(), m.clone())));
        let label = if s.mic.is_empty() {
            "系统默认".to_owned()
        } else if hub.microphones.contains(&s.mic) {
            s.mic.clone()
        } else {
            "设备离线，使用系统默认".to_owned()
        };
        let control_h = ui.ctrl_h(28., 13.);
        let wave_h = (f32::from(control_h) - f32::from(ui.s(6.))).max(14.);
        let mut devices = vec![
            setting(
                ui,
                "麦克风",
                "",
                div().max_w(ui.s(380.)).overflow_hidden().child(self.choose(
                    ui,
                    "mic",
                    label,
                    s.mic.clone(),
                    choices,
                    |s, v| s.mic = v,
                )),
            ),
            setting(
                ui,
                "测试音量",
                "仅检测本机输入电平，不发送语音。",
                row()
                    .gap(ui.s(8.))
                    .child(
                        div()
                            .h(control_h)
                            .px(ui.s(8.))
                            .flex()
                            .items_center()
                            .rounded(ui.s(8.))
                            .bg(ui.role("bg-elevated"))
                            .border_1()
                            .border_color(ui.border())
                            .child(crate::ui::waveform::qoder_live_waveform(
                                ui,
                                hub.level_history.snapshot(),
                                self.meter,
                                hub.level_history.scroll_fraction(std::time::Instant::now()),
                                hub.anim_start.elapsed().as_secs_f32(),
                                f32::from(ui.s(112.)),
                                wave_h,
                            )),
                    )
                    .child(
                        ui.button("test-mic", Variant::Outline, Size::Small)
                            .h(control_h)
                            .rounded(ui.s(8.))
                            .child(if self.meter {
                                "停止测试"
                            } else {
                                "开始测试"
                            })
                            .on_click(cx.listener(|v, _, _, cx| {
                                v.meter = !v.meter;
                                v.hub.update(cx, |h, _| h.meter_error = None);
                                v.send(Msg::Meter(v.meter), cx);
                                cx.notify();
                            })),
                    ),
            ),
        ];
        if self.meter
            && let Some(err) = &hub.meter_error
            && let Some(test) = devices.pop()
        {
            devices.push(
                column()
                    .child(test)
                    .child(error_banner(ui, err.clone()).mb(ui.s(14.))),
            );
        }
        devices.push(self.switch(
                ui,
                "麦克风热备预录",
                "保持非蓝牙麦克风待机并预录前 200ms 语音，消除长按开口漏字；关闭后仅在按键按下时临时开启。",
                s.mic_preroll,
                |s, on| s.mic_preroll = on,
            ));
        let mut audio_settings = vec![self.switch(
            ui,
            "降低系统音量",
            "停止录音后恢复音量。",
            s.lower_system_volume,
            |s, on| s.lower_system_volume = on,
        )];
        if s.lower_system_volume {
            audio_settings.push(setting(
                ui,
                "降低幅度",
                "",
                self.choose(
                    ui,
                    "duck",
                    format!("{}%", s.lower_system_volume_percent),
                    s.lower_system_volume_percent,
                    (2..=10).map(|i| (i * 10, format!("{}%", i * 10))).collect(),
                    |s, v| s.lower_system_volume_percent = v,
                ),
            ));
        }
        audio_settings.push(self.switch(ui, "提示音", "", s.sound_enabled, |s, on| {
            s.sound_enabled = on
        }));
        if s.sound_enabled {
            type Setter = fn(&mut Settings, String);
            let sounds: [(&str, &str, Setter); 3] = [
                ("开始录音", &s.sound_start, |s, v| s.sound_start = v),
                ("识别中", &s.sound_processing, |s, v| {
                    s.sound_processing = v
                }),
                ("识别出错", &s.sound_error, |s, v| s.sound_error = v),
            ];
            for (i, (name, current, set)) in sounds.into_iter().enumerate() {
                let mut opts = vec![("none".to_string(), "无".to_string())];
                opts.extend(
                    sound::list_sounds()
                        .iter()
                        .map(|item| (item.id.to_owned(), item.name.to_owned())),
                );
                let label = opts
                    .iter()
                    .find(|(k, _)| k == current)
                    .map(|(_, v)| v.clone())
                    .unwrap_or_else(|| current.to_owned());
                let selected = current.to_owned();
                audio_settings.push(setting(
                    ui,
                    name,
                    "",
                    row()
                        .gap(ui.s(8.))
                        .child(self.choose(ui, name, label, selected.clone(), opts, set))
                        .child(
                            ui.icon_button(("listen", i), "player-play", "试听")
                                .disabled(current == "none")
                                .on_click(move |_, _, _| sound::play(&selected)),
                        ),
                ));
            }
        }
        column()
            .gap(ui.s(10.))
            .pt(ui.s(14.))
            .child(title(ui, "输入设备"))
            .child(settings_group(ui, devices))
            .child(section(ui, "录音时的声音"))
            .child(settings_group(ui, audio_settings))
    }
}
