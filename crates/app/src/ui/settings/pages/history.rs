use super::{note, setting, settings_group, text_block, title};
use crate::activity::{self, SentActivity};
use crate::history::Delivery;
use crate::ui::settings::*;
use gpui_kit::component::tooltip::Tooltip;

impl SettingsView {
    pub(in crate::ui::settings) fn history(
        &self,
        ui: QTheme,
        hub: &AppHub,
        content_w: f32,
        cx: &Context<Self>,
    ) -> Div {
        let s = &hub.snapshot_settings;
        let query = self.query.read(cx).value().trim().to_lowercase();
        let filter_label = match &self.history_filter {
            HistoryFilter::All => "全部记录".to_string(),
            HistoryFilter::Delivery(status) => status.label().to_string(),
            HistoryFilter::Provider(pid) => {
                format!("{} 的记录", provider_title(&hub.plugins, pid))
            }
        };
        let mut body = column().pt(ui.s(14.)).gap(ui.s(12.)).child(
            row()
                .gap(ui.s(10.))
                .child(
                    column()
                        .flex_1()
                        .min_w_0()
                        .child(title(ui, "最近听写"))
                        .when(self.history_filter != HistoryFilter::All, |d| {
                            d.child(note(ui, filter_label))
                        }),
                )
                .child(
                    ui.button("clear-history", Variant::Outline, Size::Medium)
                        .flex_shrink_0()
                        .disabled(
                            hub.history.is_empty()
                                && hub.sent_activity.is_empty()
                                && hub.draft_recovery.is_empty()
                                && hub
                                    .last_multi_candidates
                                    .read()
                                    .unwrap_or_else(|e| e.into_inner())
                                    .is_empty(),
                        )
                        .child(icon("trash").size(ui.s(14.)))
                        .child(if self.confirm == Some(ConfirmAction::ClearHistory) {
                            "确认清空"
                        } else {
                            "清空"
                        })
                        .on_click(cx.listener(|v, _, _, cx| {
                            if v.confirm == Some(ConfirmAction::ClearHistory) {
                                v.send(Msg::ClearHistory, cx);
                                v.history_filter = HistoryFilter::All;
                                v.confirm = None;
                            } else {
                                v.confirm = Some(ConfirmAction::ClearHistory);
                            }
                            cx.notify();
                        })),
                ),
        );
        let mut preferences = vec![self.switch(
            ui,
            "保留识别历史",
            if s.history_enabled {
                "听写文字退出时清空。手动清空也会删除候选预览、未取回的文字和每日计数。"
            } else {
                "已暂停记录听写历史、候选预览和每日发送条数。"
            },
            s.history_enabled,
            |s, on| s.history_enabled = on,
        )];
        if s.history_enabled {
            preferences.push(setting(
                ui,
                "最多保留",
                "",
                self.choose(
                    ui,
                    "history-limit",
                    format!("{} 条", s.history_limit),
                    s.history_limit,
                    [10usize, 20, 50, 100]
                        .into_iter()
                        .map(|n| (n, format!("{n} 条")))
                        .collect(),
                    |s, n| s.history_limit = n,
                ),
            ));
        }
        body = body
            .child(settings_group(ui, preferences))
            .child(sent_activity(ui, &hub.sent_activity, content_w));
        let mut count = 0;
        for (i, item) in hub.history.iter().enumerate().filter(|(_, it)| {
            let matches_filter = match &self.history_filter {
                HistoryFilter::All => true,
                HistoryFilter::Delivery(status) => it.delivery == *status,
                HistoryFilter::Provider(pid) => &it.provider_id == pid,
            };
            matches_filter
                && (query.is_empty()
                    || it.text.to_lowercase().contains(&query)
                    || it.provider_name.to_lowercase().contains(&query))
        }) {
            count += 1;
            let insert = item.clone();
            let copy = item.clone();
            let card = ui.card().p(ui.s(12.));
            #[cfg(feature = "screenshots")]
            let card = card.id(("history-result", i)).test_support();
            body = body.child(
                card.gap(ui.s(8.))
                    .child(
                        row()
                            .gap(ui.s(8.))
                            .flex_wrap()
                            .child(super::provider_heading(
                                ui,
                                &item.provider_icon,
                                &item.provider_name,
                            ))
                            .child(
                                row()
                                    .flex_wrap()
                                    .gap(ui.s(8.))
                                    .child(note(ui, format_rel_time(item.ts)).whitespace_nowrap())
                                    .child(ui.badge(
                                        item.delivery.label(),
                                        match item.delivery {
                                            Delivery::Sent => Tone::Success,
                                            Delivery::Incomplete => Tone::Warning,
                                            Delivery::Draft | Delivery::Copied => Tone::Neutral,
                                        },
                                    ))
                                    .child(ui.icon_button(("copy", i), "copy", "复制").on_click(
                                        cx.listener(move |v, _, _, cx| {
                                            v.copy(copy.text.clone(), cx)
                                        }),
                                    ))
                                    .child(
                                        ui.button(("insert", i), Variant::Secondary, Size::Medium)
                                            .child("插入草稿")
                                            .on_click(cx.listener(move |v, _, w, cx| {
                                                v.go(Draft, cx);
                                                v.insert_text(insert.text.clone(), w, cx);
                                            })),
                                    ),
                            ),
                    )
                    .child(text_block(ui, item.text.clone())),
            );
        }
        if count == 0 {
            body = body.child(
                if query.is_empty() && self.history_filter == HistoryFilter::All {
                    ui.empty(
                        "history",
                        "暂无听写记录",
                        "完成一次听写后，可以在这里复制或找回文字。",
                    )
                } else {
                    ui.empty("search", "没有匹配的记录", "试试更换筛选条件或搜索关键词。")
                },
            );
        }
        body
    }
}

fn sent_activity(ui: QTheme, activity: &SentActivity, content_w: f32) -> Div {
    let today = activity::today();
    let available = (content_w / ui.ui_scale() - 54.).max(0.);
    let weeks = [activity::WEEKS, 39, 26, 13, 8]
        .into_iter()
        .find(|&n| n as f32 * 11. - 3. <= available)
        .unwrap_or(8);
    let cell = ui.s(((available + 3.) / weeks as f32 - 3.).clamp(5., 12.));
    let gap = ui.s(3.);
    let colors = [
        "usage-level-0",
        "usage-level-1",
        "usage-level-2",
        "usage-level-3",
        "usage-level-4",
        "usage-level-5",
    ]
    .map(|role| ui.role(role));
    let days: Vec<_> = SentActivity::dates(today, weeks).collect();
    let total: u64 = days
        .iter()
        .map(|&date| u64::from(activity.count(date)))
        .sum();
    let headings = column()
        .flex_shrink_0()
        .w(ui.s(20.))
        .gap(gap)
        .child(div().h(ui.s(18.)))
        .children(["一", "", "三", "", "五", "", "日"].map(|label| {
            div()
                .h(cell)
                .text_size(ui.fs(10.))
                .line_height(cell)
                .text_color(ui.subtle())
                .child(label)
        }));
    let mut calendar = row().items_start().gap(gap).child(headings);
    let mut last_label = None;
    for (i, week) in days.chunks(7).enumerate() {
        let mut heading = div().h(ui.s(18.)).w(cell).relative();
        let month = week
            .iter()
            .find(|day| day.day() == 1)
            .copied()
            .or_else(|| (i == 0 && week[0].month() == days[7].month()).then_some(week[0]));
        if let Some(date) = month
            && (i == 0 || (i + 3 <= weeks && last_label.is_none_or(|last| i >= last + 4)))
        {
            last_label = Some(i);
            heading = heading.child(
                note(ui, format!("{}月", date.month()))
                    .absolute()
                    .top_0()
                    .left_0()
                    .whitespace_nowrap(),
            );
        }
        let mut column = column().w(cell).flex_shrink_0().gap(gap).child(heading);
        for &date in week {
            let count = activity.count(date);
            let label: gpui_kit::SharedString = format!("{date} · 已发送 {count} 条听写").into();
            let square = div()
                .id(format!("activity-{date}"))
                .role(gpui_kit::Role::Image)
                .aria_label(label.clone())
                .size(cell)
                .rounded(ui.s(2.))
                .bg(colors[activity::level(count)])
                .when(date == today, |d| d.border_1().border_color(ui.subtle()))
                .hover(|d| d.border_1().border_color(ui.text()))
                .tooltip(move |w, cx| Tooltip::new(label.clone()).build(w, cx));
            #[cfg(feature = "screenshots")]
            let square = square.test_support();
            column = column.child(square);
        }
        calendar = calendar.child(column);
    }
    ui.card()
        .p(ui.s(14.))
        .gap(ui.s(8.))
        .child(
            row()
                .gap(ui.s(8.))
                .flex_wrap()
                .child(div().font_weight(FontWeight::SEMIBOLD).child("听写活动"))
                .child(div().flex_1())
                .child(note(ui, format!("近 {weeks} 周发送 {total} 条"))),
        )
        .child(calendar)
        .child(
            row()
                .gap(ui.s(6.))
                .flex_wrap()
                .child(note(ui, format!("今天 {} 条", activity.count(today))))
                .child(div().flex_1())
                .child(note(ui, "少"))
                .children(colors.map(|c| div().size(ui.s(8.)).rounded(ui.s(2.)).bg(c)))
                .child(note(ui, "多")),
        )
        .child(note(
            ui,
            "按本地日期统计成功上屏的听写。每日条数保存在本机。",
        ))
}
