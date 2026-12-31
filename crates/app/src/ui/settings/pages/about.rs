use super::{note, section, setting, settings_divider, settings_group};
use crate::timing::{LIMIT, METRICS, Summary};
use crate::ui::settings::*;
#[cfg(feature = "screenshots")]
use gpui_kit::TestSupportExt as _;
use oddly_platform as pf;

impl SettingsView {
    pub(in crate::ui::settings) fn about(
        &self,
        ui: QTheme,
        hub: &AppHub,
        content_w: f32,
        w: &Window,
        cx: &Context<Self>,
    ) -> Div {
        let s = &hub.snapshot_settings;
        column()
            .pt(ui.s(14.))
            .gap(ui.s(10.))
            .child(self.update_card(ui, hub, content_w < f32::from(ui.s(480.)), cx))
            .child(section(ui, "自动更新").mt(ui.s(14.)))
            .child(settings_group(
                ui,
                [
                    self.switch(
                        ui,
                        "自动检查更新",
                        "启动时及每 6 小时在后台检查新版本。",
                        s.auto_check_update,
                        |s, on| s.auto_check_update = on,
                    ),
                    self.switch(
                        ui,
                        "自动下载更新",
                        "发现新版本后在后台下载，下载完成后可重启更新。",
                        s.auto_download_update,
                        |s, on| s.auto_download_update = on,
                    ),
                ],
            ))
            .child(self.about_details(ui, w, cx))
            .child(section(ui, "诊断").mt(ui.s(14.)))
            .child(settings_group(
                ui,
                [setting(
                    ui,
                    "本地诊断日志",
                    "仅记录版本、时间、故障类型和崩溃源码位置，不记录录音、识别文字或异常载荷。",
                    ui.button("open-diagnostics", Variant::Outline, Size::Small)
                        .child("打开日志目录")
                        .on_click(|_, _, _| crate::diagnostics::open_logs()),
                )],
            ))
            .child(self.timing_card(ui, hub, cx))
    }

    fn about_details(&self, ui: QTheme, w: &Window, cx: &Context<Self>) -> Div {
        let repo = REPO_URL.trim_end_matches('/');
        let releases_url = format!("{repo}/releases");
        let issues_url = format!("{repo}/issues");
        let (logo_src, logo_px) = crate::assets::brand_logo(
            if ui.is_dark() {
                crate::assets::LogoVariant::FullDark
            } else {
                crate::assets::LogoVariant::FullLight
            },
            self.logo_frame,
            f32::from(ui.s(36.)),
            w,
            cx,
        );
        column()
            .gap(ui.s(10.))
            .child(section(ui, "关于 OddlyVoice").mt(ui.s(14.)))
            .child(
                row()
                    .gap(ui.s(12.))
                    .child(
                        div()
                            .size(px(logo_px))
                            .rounded(px(logo_px * 0.225))
                            .flex_shrink_0()
                            .child(img(logo_src).size(px(logo_px))),
                    )
                    .child(
                        column()
                            .min_w_0()
                            .child("开源桌面语音听写工作台")
                            .child(note(ui, "MIT 开源协议")),
                    ),
            )
            .child(
                row()
                    .gap(ui.s(6.))
                    .flex_wrap()
                    .child(
                        ui.button("about-open-repo", Variant::Outline, Size::Small)
                            .child("开源仓库")
                            .child(icon("external-link").size(ui.s(13.)))
                            .on_click(move |_, _, _| pf::open_url(repo)),
                    )
                    .child(
                        ui.icon_button("about-copy-repo", "copy", "复制仓库地址")
                            .on_click(cx.listener(move |v, _, _, cx| v.copy(repo.into(), cx))),
                    )
                    .child(
                        ui.button("about-releases", Variant::Outline, Size::Small)
                            .child("发布日志")
                            .on_click(move |_, _, _| pf::open_url(&releases_url)),
                    )
                    .child(
                        ui.button("about-issues", Variant::Outline, Size::Small)
                            .child("问题反馈")
                            .on_click(move |_, _, _| pf::open_url(&issues_url)),
                    )
                    .child(
                        ui.button("about-plugins", Variant::Outline, Size::Small)
                            .child("管理语音插件")
                            .on_click(cx.listener(|v, _, _, cx| v.go(InstalledPlugins, cx))),
                    ),
            )
            .child(note(
                ui,
                "支持 OpenAI Audio API、流式 WebSocket 和 Wyoming。源码及发行包不含第三方私有密钥或未授权接口。外部语音插件由用户导入，受域名白名单保护，使用须遵循相应服务条款。",
            ))
    }

    fn timing_card(&self, ui: QTheme, hub: &AppHub, cx: &Context<Self>) -> Div {
        let state = self.hub.clone();
        let stats = &hub.timing;
        let enabled = stats.enabled();
        let toggle = ui
            .switch("timing-toggle", "听写耗时统计", SwitchSize::Medium, enabled)
            .on_change(move |on, _, _, cx| state.update(cx, |h, cx| h.reset_timing(on, cx)));
        let mut controls = row().gap(ui.s(12.));
        if enabled {
            controls = controls.child(
                ui.button("timing-clear", Variant::Outline, Size::Small)
                    .child("清空统计")
                    .on_click(cx.listener(|v, _, _, cx| {
                        v.hub.update(cx, |h, cx| h.reset_timing(true, cx))
                    })),
            );
        }
        let mut body = column().flex_shrink_0().gap(ui.s(10.)).child(settings_group(ui, [setting(
            ui,
            "听写耗时统计",
            format!("每类只保留最近 {LIMIT} 次成功交付的耗时。仅存于内存，关闭统计或退出即清空。"),
            controls.child(toggle),
        )]));
        if !enabled {
            return body;
        }
        if stats.groups().next().is_none() {
            return body.child(note(
                ui,
                "请用快捷键向其他应用听写。草稿、渠道对比和仅复制到剪贴板的结果不计入统计。",
            ));
        }
        for (route, group) in stats.groups() {
            let header = row()
                .justify_between()
                .child(div().font_weight(FontWeight::SEMIBOLD).child(route.label()))
                .child(ui.badge(format!("{} 次", group.len()), Tone::Info));
            let mut card = ui
                .card()
                .id(("timing-result", route as usize))
                .p(ui.s(14.))
                .gap(ui.s(8.))
                .child(header)
                .child(
                    timing_row(
                        ui,
                        "阶段（毫秒）",
                        ["样本", "最近", "P50", "P95", "P99"].map(str::to_owned),
                    )
                    .text_color(ui.subtle()),
                );
            for (i, name) in METRICS.iter().enumerate() {
                let summary = Summary::for_metric(group, i);
                let ms = |t: Option<std::time::Duration>| match t {
                    Some(d) if d.as_millis() == 0 => "<1".into(),
                    Some(d) => d.as_millis().to_string(),
                    None => "—".into(),
                };
                let line = timing_row(
                    ui,
                    name,
                    [
                        summary.count.to_string(),
                        ms(summary.last),
                        ms(summary.p50),
                        ms(summary.p95),
                        ms(summary.p99),
                    ],
                );
                if i + 1 == METRICS.len() {
                    card = card
                        .child(settings_divider(ui, "timing-total-divider"))
                        .child(
                            line.font_weight(FontWeight::SEMIBOLD)
                                .text_color(ui.primary()),
                        );
                } else {
                    card = card.child(line);
                }
            }
            #[cfg(feature = "screenshots")]
            let card = card.test_support();
            body = body.child(card);
        }
        body.child(note(ui, "P50 为中位数。P95 和 P99 分别在 20 和 100 个有效样本后显示。交付完成以应用收到成功结果为准，目标窗口显示可能稍晚。"))
    }

    fn update_card(&self, ui: QTheme, hub: &AppHub, compact: bool, cx: &Context<Self>) -> Div {
        let cur = updater::current_version();
        let elapsed = hub.anim_start.elapsed().as_secs_f32();
        let reduce = cx.reduce_motion();
        let (badge_txt, badge_tone, detail, action_el) = match &hub.update_state {
            UpdateState::Idle => (
                String::new(),
                Tone::Neutral,
                "Windows 便携版".to_string(),
                ui.button("check-update", Variant::Primary, Size::Medium)
                    .child(icon("refresh").size(ui.s(14.)))
                    .child("检查更新")
                    .on_click(cx.listener(|v, _, _, cx| v.hub.read(cx).check_for_updates(true)))
                    .into_any_element(),
            ),
            UpdateState::Checking => (
                "检查中".to_string(),
                Tone::Info,
                "正在连接更新服务器获取最新版本信息…".to_string(),
                ui.button("check-update", Variant::Primary, Size::Medium)
                    .disabled(true)
                    .child(motion::qoder_loader_comet(
                        ui.primary(),
                        elapsed,
                        f32::from(ui.s(14.0)),
                        reduce,
                    ))
                    .child("检查中…")
                    .into_any_element(),
            ),
            UpdateState::UpToDate => (
                "已是最新版本".to_string(),
                Tone::Success,
                "Windows 便携版".to_string(),
                ui.button("check-update", Variant::Primary, Size::Medium)
                    .child(icon("refresh").size(ui.s(14.)))
                    .child("重新检查")
                    .on_click(cx.listener(|v, _, _, cx| v.hub.read(cx).check_for_updates(true)))
                    .into_any_element(),
            ),
            UpdateState::Available(info) => (
                format!("发现 v{}", info.version),
                Tone::Info,
                if info.notes.trim().is_empty() {
                    format!(
                        "新版本 {} 已发布，可下载单文件程序并一键重启更新。",
                        info.asset_name
                    )
                } else {
                    info.notes.lines().next().unwrap_or("").trim().to_string()
                },
                ui.primary_button("download-update", format!("下载 v{}", info.version))
                    .on_click(cx.listener(|v, _, _, cx| v.hub.read(cx).download_available_update()))
                    .into_any_element(),
            ),
            UpdateState::Downloading {
                info,
                progress,
                downloaded,
                total,
            } => {
                let mb = |b: u64| format!("{:.1} MB", b as f64 / (1024.0 * 1024.0));
                let desc = match total {
                    Some(t) if *t > 0 => format!(
                        "正在下载 {}（{} / {}）",
                        info.asset_name,
                        mb(*downloaded),
                        mb(*t)
                    ),
                    _ => format!("正在下载 {}（{}）", info.asset_name, mb(*downloaded)),
                };
                (
                    format!("下载中 {:.0}%", progress * 100.),
                    Tone::Info,
                    desc,
                    div()
                        .when(compact, |el| el.w_full())
                        .when(!compact, |el| el.w(ui.s(148.)))
                        .child(ui.progress("update-progress", "更新下载进度", progress * 100.))
                        .into_any_element(),
                )
            }
            UpdateState::Ready { info, .. } => (
                format!("v{} 已就绪", info.version),
                Tone::Success,
                "新版本单 .exe 已下载并校验完成，点击立即替换并重启 OddlyVoice。".to_string(),
                ui.primary_button("restart-update", "一键重启更新")
                    .on_click(cx.listener(|v, _, _, cx| {
                        v.hub.update(cx, |h, cx| h.apply_update_and_restart(cx))
                    }))
                    .into_any_element(),
            ),
            UpdateState::Applying { version } => (
                "正在重启".to_string(),
                Tone::Warning,
                format!("正在应用 v{version} 并重新启动 OddlyVoice…"),
                ui.button("restart-update", Variant::Secondary, Size::Medium)
                    .disabled(true)
                    .child(motion::qoder_thinking_matrix(
                        ui.primary(),
                        elapsed,
                        f32::from(ui.s(12.0)),
                        reduce,
                    ))
                    .child("正在重启…")
                    .into_any_element(),
            ),
            UpdateState::Error(err) => (
                "更新未完成".to_string(),
                Tone::Danger,
                err.clone(),
                ui.button("check-update", Variant::Primary, Size::Medium)
                    .child(icon("refresh").size(ui.s(14.)))
                    .child("重试")
                    .on_click(cx.listener(|v, _, _, cx| v.hub.read(cx).check_for_updates(true)))
                    .into_any_element(),
            ),
        };
        let summary = column()
            .flex_1()
            .min_w_0()
            .gap(ui.s(4.))
            .child(
                row()
                    .flex_wrap()
                    .gap(ui.s(8.))
                    .child(
                        div()
                            .text_size(ui.fs(16.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(format!("当前版本 v{cur}")),
                    )
                    .when(!badge_txt.is_empty(), |el| {
                        el.child(ui.badge(badge_txt, badge_tone))
                    }),
            )
            .child(note(ui, detail));
        ui.card().p(ui.s(16.)).child(
            (if compact {
                column().items_start()
            } else {
                row()
            })
            .gap(ui.s(12.))
            .child(
                row()
                    .when(compact, |el| el.w_full())
                    .when(!compact, |el| el.flex_1())
                    .min_w_0()
                    .gap(ui.s(12.))
                    .items_start()
                    .child(
                        row()
                            .justify_center()
                            .size(ui.s(38.))
                            .flex_shrink_0()
                            .rounded(ui.s(10.))
                            .bg(ui.role("primary-bg"))
                            .text_color(ui.primary())
                            .child(icon("refresh").size(ui.s(18.))),
                    )
                    .child(summary),
            )
            .child(action_el),
        )
    }
}

fn timing_row(ui: QTheme, label: &'static str, values: [String; 5]) -> Div {
    row()
        .w_full()
        .text_size(ui.fs(12.))
        .gap(ui.s(4.))
        .child(div().w(ui.s(132.)).child(label))
        .children(
            values
                .into_iter()
                .map(|value| div().flex_1().min_w_0().text_right().child(value)),
        )
}
