use super::{note, text_block, title};
use crate::ui::settings::*;

impl SettingsView {
    pub(in crate::ui::settings) fn compare(
        &self,
        ui: QTheme,
        hub: &AppHub,
        cx: &Context<Self>,
    ) -> Div {
        let state = &hub.compare;
        let ready = hub
            .plugins
            .iter()
            .filter(|plugin| {
                hub.snapshot_settings
                    .plugin_unavailable_reason(plugin)
                    .is_none()
            })
            .count();
        let mut body = column()
            .pt(ui.s(14.))
            .gap(ui.s(14.))
            .child(title(ui, "对比同一段语音"))
            .child(note(
                ui,
                format!("{ready} 个插件可用。开始后，同一段语音会发送给这些插件，结果保留在此页。"),
            ))
            .child(
                row()
                    .gap(ui.s(10.))
                    .flex_wrap()
                    .child(
                        ui.button(
                            "compare-start",
                            if state.recording {
                                Variant::Danger
                            } else {
                                Variant::Primary
                            },
                            Size::Medium,
                        )
                        .disabled(if state.active {
                            !state.recording
                        } else {
                            ready < 2
                        })
                        .child(icon("microphone"))
                        .child(if state.recording {
                            "结束录音"
                        } else if state.active {
                            "识别中…"
                        } else {
                            "开始对比"
                        })
                        .on_click(cx.listener(|v, _, _, cx| v.send(Msg::CompareToggle, cx))),
                    )
                    .when(!state.active, |r| {
                        r.child(
                            ui.button("compare-manage", Variant::Outline, Size::Medium)
                                .child("已安装插件")
                                .on_click(cx.listener(|v, _, _, cx| v.go(InstalledPlugins, cx))),
                        )
                    })
                    .when(state.active, |r| {
                        r.child(
                            ui.button("compare-stop", Variant::Ghost, Size::Medium)
                                .child("取消")
                                .on_click(cx.listener(|v, _, _, cx| v.send(Msg::CompareStop, cx))),
                        )
                    })
                    .when(state.recording, |r| {
                        r.child(crate::ui::waveform::qoder_live_waveform(
                            ui,
                            hub.level_history.snapshot(),
                            true,
                            hub.level_history.scroll_fraction(std::time::Instant::now()),
                            hub.anim_start.elapsed().as_secs_f32(),
                            f32::from(ui.s(116.)),
                            f32::from(ui.s(24.)),
                        ))
                        .child(note(
                            ui,
                            format!(
                                "{} 秒",
                                state.started_at.map_or(0, |t| t.elapsed().as_secs())
                            ),
                        ))
                    }),
            );
        if state.rows.is_empty() {
            if ready < 2 && !state.active {
                return body.child(ui.empty(
                    "chart-bar",
                    "对比需要至少两个可用插件",
                    "打开「已安装插件」完成配置，或添加其他语音插件。",
                ));
            }
            return body.child(ui.empty(
                "chart-bar",
                "等待录音",
                "在这里查看各语音插件的转写文字和定稿耗时。",
            ));
        }
        let elapsed = hub.anim_start.elapsed().as_secs_f32();
        let reduce = cx.reduce_motion();
        for (i, r) in state.rows.iter().enumerate() {
            let (label, tone) = match r.state {
                RowState::Listen => ("聆听中", Tone::Info),
                RowState::Wait => ("处理中", Tone::Warning),
                RowState::Final => ("已定稿", Tone::Success),
                RowState::Skip => ("已跳过", Tone::Neutral),
                RowState::Error => ("失败", Tone::Danger),
            };
            let result = r.text.clone();
            body = body.child(
                column()
                    .pb(ui.s(10.))
                    .gap(ui.s(4.))
                    .border_b_1()
                    .border_color(ui.border())
                    .child(
                        row()
                            .gap(ui.s(8.))
                            .flex_wrap()
                            .child(render_provider_icon(ui, &r.provider_icon, 18.))
                            .child(r.provider_name.clone())
                            .when(r.requires_login, |d| d.child(login_required_badge(ui)))
                            .child(ui.badge(label, tone))
                            .when(r.state == RowState::Listen, |d| {
                                d.child(crate::ui::waveform::qoder_speech_indicator(
                                    ui.primary(),
                                    hub.level,
                                    true,
                                    elapsed,
                                    f32::from(ui.s(14.0)),
                                ))
                            })
                            .when(r.state == RowState::Wait, |d| {
                                d.child(motion::qoder_thinking_matrix(
                                    ui.primary(),
                                    elapsed,
                                    f32::from(ui.s(12.0)),
                                    reduce,
                                ))
                            })
                            .when_some(r.ms, |d, ms| d.child(note(ui, format!("{ms} ms"))))
                            .child(div().flex_1())
                            .when(r.state == RowState::Final, |d| {
                                d.child(ui.icon_button(("result", i), "copy", "复制").on_click(
                                    cx.listener(move |v, _, _, cx| v.copy(result.clone(), cx)),
                                ))
                            }),
                    )
                    .child(text_block(ui, r.text.clone())),
            );
        }
        body
    }
}
