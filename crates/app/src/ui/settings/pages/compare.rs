use super::{error_banner, note, text_block, title};
use crate::controller::Row;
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
        let controls = row()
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
                .child(icon(if state.recording {
                    "player-stop-filled"
                } else {
                    "microphone"
                }))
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
            });
        let status = if state.recording {
            "正在录音，点击「结束录音」后查看各插件的定稿。".into()
        } else if state.active {
            "正在等待各插件完成转写。".into()
        } else {
            format!("{ready} 个插件可用。开始后，同一段语音会发送给这些插件，结果保留在此页。")
        };
        let body = column()
            .pt(ui.s(14.))
            .gap(ui.s(16.))
            .child(title(ui, "对比同一段语音"))
            .child(
                ui.card()
                    .p(ui.s(16.))
                    .gap(ui.s(12.))
                    .child(note(ui, status))
                    .child(controls),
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
        let timings = (!state.active).then(|| timing_range(&state.rows)).flatten();
        let mut results = column()
            .gap(ui.s(8.))
            .child(div().font_weight(FontWeight::SEMIBOLD).child("转写结果"));
        if timings.is_some() {
            results = results.child(note(ui, "耗时从结束录音起算，横条越短表示定稿越快。"));
        }
        for (i, r) in state.rows.iter().enumerate() {
            let (label, tone) = match r.state {
                RowState::Listen => ("聆听中", Tone::Info),
                RowState::Wait => ("处理中", Tone::Warning),
                RowState::Final => ("已定稿", Tone::Success),
                RowState::Skip => ("已跳过", Tone::Neutral),
                RowState::Error => ("失败", Tone::Danger),
            };
            let result = r.text.clone();
            let timing = final_ms(r);
            let fastest = timings.is_some_and(|(min, _)| timing == Some(min));
            let card = ui
                .card()
                .p(ui.s(12.))
                .gap(ui.s(8.))
                .when(fastest, |d| d.border_color(ui.role("success-border")));
            #[cfg(feature = "screenshots")]
            let card = card.id(("compare-result", i)).test_support();
            let mut card = card.child(
                row()
                    .gap(ui.s(8.))
                    .flex_wrap()
                    .child(super::provider_heading(
                        ui,
                        &r.provider_icon,
                        &r.provider_name,
                    ))
                    .child(
                        row()
                            .flex_wrap()
                            .gap(ui.s(6.))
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
                            .when_some(timing, |d, ms| {
                                let label = note(ui, format!("{ms} ms")).whitespace_nowrap();
                                #[cfg(feature = "screenshots")]
                                let label = label.id(("compare-time", i)).test_support();
                                d.child(label)
                            })
                            .when(fastest, |d| {
                                let badge = ui.badge("最快", Tone::Success);
                                #[cfg(feature = "screenshots")]
                                let badge = badge.id(("compare-fastest", i)).test_support();
                                d.child(badge)
                            })
                            .when(
                                !result.trim().is_empty() && r.state == RowState::Final,
                                |d| {
                                    d.child(ui.icon_button(("result", i), "copy", "复制").on_click(
                                        cx.listener(move |v, _, _, cx| v.copy(result.clone(), cx)),
                                    ))
                                },
                            ),
                    ),
            );
            if let (Some(ms), Some((_, max))) = (timing, timings) {
                card = card.child(
                    ui.progress(
                        ("compare-latency", i),
                        format!("{} 定稿耗时 {ms} 毫秒", r.provider_name),
                        ms as f32 / max.max(1) as f32 * 100.,
                    )
                    .h(ui.s(4.))
                    .when(fastest, |p| p.color(ui.role("success"))),
                );
            }
            if r.state == RowState::Error {
                let error = error_banner(ui, r.text.clone());
                #[cfg(feature = "screenshots")]
                let error = error.id(("compare-error", i)).test_support();
                card = card.child(error);
            } else if r.state == RowState::Final && !r.diff_segs.is_empty() {
                card = card.child(div().w_full().line_height(ui.fs(22.)).child(
                    crate::ui::pick::build_diff_styled_text(
                        &r.text,
                        &r.diff_segs,
                        ui.role("primary-text"),
                    ),
                ));
            } else if !r.text.is_empty() {
                card = card.child(text_block(ui, r.text.clone()));
            }
            results = results.child(card);
        }
        body.child(results)
    }
}

fn final_ms(row: &Row) -> Option<u64> {
    if row.state == RowState::Final && !row.text.trim().is_empty() {
        row.ms
    } else {
        None
    }
}

fn timing_range(rows: &[Row]) -> Option<(u64, u64)> {
    let mut timings = rows.iter().filter_map(final_ms);
    let first = timings.next()?;
    let second = timings.next()?;
    Some(
        timings.fold((first.min(second), first.max(second)), |(min, max), ms| {
            (min.min(ms), max.max(ms))
        }),
    )
}
