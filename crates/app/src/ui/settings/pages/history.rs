use super::{note, setting, text_block, title};
use crate::ui::settings::*;

impl SettingsView {
    pub(in crate::ui::settings) fn history(
        &self,
        ui: QTheme,
        hub: &AppHub,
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
        let mut body = column()
            .pt(ui.s(14.))
            .gap(ui.s(12.))
            .child(
                row()
                    .gap(ui.s(10.))
                    .child(title(ui, "最近听写"))
                    .when(self.history_filter != HistoryFilter::All, |r| {
                        r.child(ui.badge(filter_label, Tone::Neutral))
                    })
                    .child(div().flex_1())
                    .child(
                        ui.button("clear-history", Variant::Outline, Size::Medium)
                            .disabled(hub.history.is_empty() && hub.draft_recovery.is_empty() && hub.last_multi_candidates.read().unwrap_or_else(|e| e.into_inner()).is_empty())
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
            )
            .child(self.switch(
                ui,
                "保留识别历史",
                if s.history_enabled {
                    "退出时自动清空。手动清空会同时删除候选预览和未取回文字，保留独立草稿和对比结果。"
                } else {
                    "已暂停新增历史和候选预览。清空会删除已有历史、候选预览和未取回文字，退出后自动清空。"
                },
                s.history_enabled,
                |s, on| s.history_enabled = on,
            ));
        if s.history_enabled {
            body = body.child(setting(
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
            body = body.child(
                column()
                    .gap(ui.s(8.))
                    .pb(ui.s(12.))
                    .border_b_1()
                    .border_color(ui.border())
                    .child(
                        row()
                            .gap(ui.s(8.))
                            .child(render_provider_icon(ui, &item.provider_icon, 18.))
                            .child(item.provider_name.clone())
                            .child(note(ui, format_rel_time(item.ts)))
                            .child(ui.badge(item.delivery.label(), Tone::Neutral))
                            .child(div().flex_1())
                            .child(ui.icon_button(("copy", i), "copy", "复制").on_click(
                                cx.listener(move |v, _, _, cx| v.copy(copy.text.clone(), cx)),
                            ))
                            .child(
                                ui.button(("insert", i), Variant::Secondary, Size::Medium)
                                    .child("插入草稿")
                                    .on_click(cx.listener(move |v, _, w, cx| {
                                        v.go(Draft, cx);
                                        v.insert_text(insert.text.clone(), w, cx);
                                    })),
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
