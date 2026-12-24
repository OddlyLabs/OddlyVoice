use super::{note, setting, title};
use crate::ui::settings::*;
use oddly_core::plugin::TransportSpec;

impl SettingsView {
    pub(in crate::ui::settings) fn installed_plugins(
        &self,
        ui: QTheme,
        hub: &AppHub,
        content_w: f32,
        cx: &Context<Self>,
    ) -> Div {
        let s = &hub.snapshot_settings;
        let compact = content_w < 580. * ui.ui_scale();
        let multi = s.is_multi();
        let ready_count = hub
            .plugins
            .iter()
            .filter(|p| s.plugin_unavailable_reason(p).is_none())
            .count();
        let selected_ready = hub
            .plugins
            .iter()
            .filter(|p| {
                s.multi.contains(&p.manifest.id) && s.plugin_unavailable_reason(p).is_none()
            })
            .count();
        let review_count = hub.pending_import_count();
        let add_label = if review_count > 0 {
            format!("待确认安装 ({review_count})")
        } else {
            "添加插件".into()
        };
        let body = column().pt(ui.s(12.)).gap(ui.s(12.)).child(
            row()
                .flex_wrap()
                .gap(ui.s(8.))
                .justify_between()
                .child(
                    column()
                        .min_w_0()
                        .child(title(ui, "语音插件"))
                        .child(note(ui, "配置语音插件，选择听写使用的渠道。")),
                )
                .child(
                    ui.primary_button("installed-add", add_label)
                        .child(icon("plus").size(ui.s(14.)))
                        .on_click(cx.listener(|v, _, _, cx| v.go(AddPlugins, cx))),
                ),
        );
        if hub.plugins.is_empty() {
            return body.child(ui.empty(
                "puzzle",
                "还没有语音插件",
                "添加插件后，即可在这里配置并选用。",
            ));
        }

        let mode_hint = if multi {
            format!(
                "已选 {} 个 · {} 个可用 · 至少保留 2 个选中项",
                s.multi.len(),
                selected_ready
            )
        } else if ready_count >= 2 {
            "开启后，同一段语音会发送给所选的可用插件。".into()
        } else {
            "配置好至少两个插件后，可并行识别同一段语音。".into()
        };
        let body = body.child(setting(
            ui,
            "多渠道识别",
            mode_hint,
            ui.switch_with_state(
                "channels-multi",
                "多渠道识别",
                SwitchSize::Medium,
                multi,
                !multi && ready_count < 2,
            )
            .on_change({
                let owner = cx.weak_entity();
                move |on, _, _, cx| {
                    let _ = owner.update(cx, |v, cx| v.set_multi_channel(on, cx));
                }
            }),
        ));
        let mut list = ui.card().id("installed-plugin-list");
        for p in s.ordered_plugins(&hub.plugins) {
            let pid = &p.manifest.id;
            let picks = s.pick_count(pid);
            let selected = if multi {
                s.multi.contains(pid)
            } else {
                &s.channel == pid
            };
            let unavailable = s.plugin_unavailable_reason(p);
            let has_schema = !p.manifest.config_schema.is_empty();
            let editing_here = self.editing_plugin.as_ref() == Some(pid);
            let confirming =
                matches!(&self.confirm, Some(ConfirmAction::UninstallPlugin(id)) if id == pid);

            let name_and_status = column()
                .flex_1()
                .min_w_0()
                .gap(ui.s(3.))
                .child(
                    div()
                        .font_weight(FontWeight::MEDIUM)
                        .child(p.manifest.name.clone()),
                )
                .child(
                    row()
                        .flex_wrap()
                        .gap(ui.s(4.))
                        .child(ui.badge(
                            unavailable.as_deref().unwrap_or("可用").to_owned(),
                            if unavailable.is_some() {
                                Tone::Warning
                            } else {
                                Tone::Success
                            },
                        ))
                        .child(ui.badge(p.manifest.transport.protocol_label(), Tone::Neutral))
                        .when(s.auto_sort_channels && picks > 0, |r| {
                            r.child(ui.badge(format!("选用 {picks} 次"), Tone::Info))
                        })
                        .when(p.builtin, |r| r.child(ui.badge("内置", Tone::Neutral)))
                        .when(p.manifest.needs_login(), |r| {
                            r.child(login_required_badge(ui))
                        }),
                )
                .when(!p.manifest.description.is_empty() && !compact, |c| {
                    c.child(note(ui, p.manifest.description.clone()).truncate())
                });
            let mut actions = row().gap(ui.s(6.)).flex_wrap().justify_end();
            if has_schema {
                let id = pid.clone();
                actions = actions.child(
                    ui.button(
                        format!("plugin-cfg-{pid}"),
                        if editing_here {
                            Variant::Secondary
                        } else {
                            Variant::Ghost
                        },
                        Size::Small,
                    )
                    .accessibility_label(format!("配置 {}", p.manifest.name))
                    .aria_expanded(editing_here)
                    .child(icon("settings").size(ui.s(13.)))
                    .child(if editing_here { "配置中" } else { "配置" })
                    .on_click(
                        cx.listener(move |v, _, w, cx| v.toggle_plugin_config(id.clone(), w, cx)),
                    ),
                );
            }
            if !p.builtin {
                let id = pid.clone();
                actions = actions.child(
                    ui.icon_button(
                        format!("plugin-del-{pid}"),
                        "trash",
                        format!("卸载 {}", p.manifest.name),
                    )
                    .on_click(cx.listener(move |v, _, w, cx| {
                        v.confirm = Some(ConfirmAction::UninstallPlugin(id.clone()));
                        v.revealed_plugin = None;
                        Self::reveal_after_layout(v.uninstall_anchor.clone(), w);
                        cx.notify();
                    })),
                );
            }
            if multi {
                let locked = selected && s.multi.len() <= 2;
                let label = if locked {
                    format!("{}，至少需保留两个选中项", p.manifest.name)
                } else {
                    format!("让 {} 参与多渠道识别", p.manifest.name)
                };
                let hub_ent = self.hub.clone();
                let id = pid.clone();
                actions = actions.child(
                    row()
                        .gap(ui.s(5.))
                        .child(note(ui, if selected { "已选" } else { "参与识别" }))
                        .child(
                            ui.switch_with_state(
                                format!("multi-sw-{pid}"),
                                label,
                                SwitchSize::Small,
                                selected,
                                locked || (!selected && unavailable.is_some()),
                            )
                            .on_change(move |on, _, _, cx| {
                                hub_ent.update(cx, |h, cx| {
                                    h.update_settings(cx, |s| {
                                        if on && !s.multi.contains(&id) {
                                            s.multi.push(id.clone());
                                        } else if !on && s.multi.len() > 2 {
                                            s.multi.retain(|c| c != &id);
                                        }
                                    });
                                });
                            }),
                        ),
                );
            } else if selected {
                actions = actions.child(ui.badge("当前渠道", Tone::Info));
            } else {
                let id = pid.clone();
                actions = actions.child(
                    ui.button(format!("use-plugin-{pid}"), Variant::Outline, Size::Small)
                        .disabled(unavailable.is_some())
                        .accessibility_label(format!("使用 {} 听写", p.manifest.name))
                        .child("选用")
                        .on_click(cx.listener(move |v, _, _, cx| v.use_channel(id.clone(), cx))),
                );
            }

            let content = row()
                .gap(ui.s(10.))
                .child(render_provider_icon(ui, &p.manifest.icon_key(), 28.))
                .child(name_and_status);
            let line = if compact {
                ui.table_row()
                    .flex_col()
                    .items_stretch()
                    .gap(ui.s(6.))
                    .child(content)
                    .child(actions)
            } else {
                ui.table_row()
                    .child(content.flex_1().min_w_0())
                    .child(actions.flex_shrink_0())
            };
            list = list.child(line.id(format!("plugin-row-{pid}")).py(ui.s(8.)).when(
                self.revealed_plugin.as_ref() == Some(pid),
                |r| {
                    r.anchor_scroll(Some(self.plugin_row_anchor.clone()))
                        .bg(ui.role("primary-bg"))
                },
            ));
            if confirming {
                let id = pid.clone();
                let cancel_id = pid.clone();
                let name = p.manifest.name.clone();
                list = list.child(
                    column()
                        .id("uninstall-review")
                        .anchor_scroll(Some(self.uninstall_anchor.clone()))
                        .p(ui.s(12.))
                        .gap(ui.s(8.))
                        .bg(ui.role("warning-bg"))
                        .child(note(
                            ui,
                            format!("卸载「{name}」并删除它在 OddlyVoice 中的配置？"),
                        ))
                        .child(
                            row()
                                .gap(ui.s(8.))
                                .flex_wrap()
                                .justify_end()
                                .child(
                                    ui.button("uninstall-cancel", Variant::Ghost, Size::Small)
                                        .child("取消")
                                        .on_click(cx.listener(move |v, _, w, cx| {
                                            v.confirm = None;
                                            v.locate_plugin(cancel_id.clone(), w, cx);
                                        })),
                                )
                                .child(
                                    ui.button("uninstall-confirm", Variant::Danger, Size::Small)
                                        .child("确认卸载")
                                        .on_click(cx.listener(move |v, _, _, cx| {
                                            let res = v
                                                .hub
                                                .update(cx, |h, cx| h.uninstall_plugin(&id, cx));
                                            v.confirm = None;
                                            match res {
                                                Ok(()) => v.toast(format!("已卸载「{name}」"), cx),
                                                Err(err) => v.toast(format!("卸载失败。{err}"), cx),
                                            }
                                        })),
                                ),
                        ),
                );
            }
            if editing_here {
                list = list.child(
                    column()
                        .id("plugin-config-drawer")
                        .anchor_scroll(Some(self.editing_anchor.clone()))
                        .child(self.plugin_config_drawer(ui, hub, p, compact, cx)),
                );
            }
        }

        body.child(list)
    }

    pub(in crate::ui::settings) fn candidate_overlay_preferences(
        &self,
        ui: QTheme,
        s: &Settings,
    ) -> Div {
        column()
            .pt(ui.s(14.))
            .gap(ui.s(10.))
            .child(title(ui, "选择听写结果"))
            .child(note(ui, "设置多渠道听写时如何显示和选择候选结果。"))
            .child(setting(
                ui,
                "多渠道交互模式",
                s.pick_mode.desc(),
                self.choose(
                    ui,
                    "pick-mode",
                    s.pick_mode.label(),
                    s.pick_mode,
                    PickMode::ALL
                        .into_iter()
                        .map(|m| (m, m.label().into()))
                        .collect(),
                    |s, v| {
                        s.pick_mode = v;
                        s.pick_compact_while_recording = v != PickMode::Expanded;
                    },
                ),
            ))
            .child(setting(
                ui,
                "浮窗收起位置",
                "收起候选浮窗后停靠在屏幕顶部或底部。",
                self.choose(
                    ui,
                    "pick-dock-edge",
                    s.pick_dock_edge.label(),
                    s.pick_dock_edge,
                    [PickDockEdge::Bottom, PickDockEdge::Top]
                        .into_iter()
                        .map(|edge| (edge, edge.label().into()))
                        .collect(),
                    |s, v| s.pick_dock_edge = v,
                ),
            ))
            .child(self.switch(
                ui,
                "点击选项框外自动关闭",
                "录音结束后，点击候选选项框外部区域自动关闭弹窗。",
                s.pick_click_outside_close,
                |s, on| s.pick_click_outside_close = on,
            ))
            .child(self.switch(
                ui,
                "按选用次数排序",
                "多渠道候选结果会优先显示常选渠道。关闭后恢复原顺序，暂停计数并保留已有记录。",
                s.auto_sort_channels,
                |s, on| s.auto_sort_channels = on,
            ))
    }

    fn plugin_config_drawer(
        &self,
        ui: QTheme,
        hub: &AppHub,
        p: &InstalledPlugin,
        compact: bool,
        cx: &Context<Self>,
    ) -> Div {
        let drawer_e = self.drawer_ease(cx.reduce_motion());
        let elapsed = hub.anim_start.elapsed().as_secs_f32();
        let reduce = cx.reduce_motion();
        let mut box_col = column()
            .child(
                div()
                    .font_weight(FontWeight::MEDIUM)
                    .child(format!("配置 {}", p.manifest.name)),
            )
            .px(ui.s(16.))
            .pt(px(f32::from(ui.s(14.)) + (1.0 - drawer_e) * 5.0))
            .pb(ui.s(14.))
            .gap(ui.s(10.))
            .opacity(0.35 + 0.65 * drawer_e)
            .bg(ui.role("bg-elevated"))
            .border_b_1()
            .border_color(ui.role("border-quaternary"));

        let is_system_speech = matches!(p.manifest.transport, TransportSpec::SystemSpeech { .. });
        if p.manifest.transport.requires_local_exec() && !p.approved_local_exec {
            box_col = box_col.child(
                row()
                    .gap(ui.s(8.))
                    .flex_wrap()
                    .child(note(ui, "此插件需要本地命令授权。请重新导入并确认安装。"))
                    .child(
                        ui.button("cfg-reimport", Variant::Outline, Size::Small)
                            .child("添加插件")
                            .on_click(cx.listener(|v, _, _, cx| v.go(AddPlugins, cx))),
                    ),
            );
        }
        if is_system_speech {
            let current_lang = self
                .plugin_field_inputs
                .get("language")
                .map(|e| e.read(cx).value().trim().to_string())
                .unwrap_or_default();
            let mut lang_pills = row().gap(ui.s(6.)).flex_wrap();
            lang_pills = lang_pills.child(
                ui.button(
                    "sys-lang-auto",
                    if current_lang.is_empty() {
                        Variant::Secondary
                    } else {
                        Variant::Outline
                    },
                    Size::Small,
                )
                .when(current_lang.is_empty(), |b| {
                    b.child(icon("check").size(ui.s(12.)))
                })
                .child("跟随系统默认")
                .on_click(cx.listener(move |v, _, w, cx| {
                    v.set_system_speech_language(String::new(), w, cx);
                })),
            );
            for (li, lang) in self.system_speech_langs.iter().enumerate() {
                let active = current_lang.eq_ignore_ascii_case(&lang.tag);
                let tag_l = lang.tag.clone();
                lang_pills = lang_pills.child(
                    ui.button(
                        ("sys-lang", li),
                        if active {
                            Variant::Secondary
                        } else {
                            Variant::Outline
                        },
                        Size::Small,
                    )
                    .when(active, |b| b.child(icon("check").size(ui.s(12.))))
                    .child(format!("{} ({})", lang.name, lang.tag))
                    .on_click(cx.listener(move |v, _, w, cx| {
                        v.set_system_speech_language(tag_l.clone(), w, cx);
                    })),
                );
            }
            box_col = box_col
                .child(
                    row()
                        .gap(ui.s(8.))
                        .child(
                            div()
                                .text_size(ui.fs(12.5))
                                .font_weight(FontWeight::MEDIUM)
                                .child("已安装的系统语音语言"),
                        )
                        .child(div().flex_1())
                        .child(
                            ui.button("sys-lang-refresh", Variant::Ghost, Size::Small)
                                .child(icon("refresh").size(ui.s(13.)))
                                .child("刷新语言包")
                                .on_click(cx.listener(|v, _, _, cx| {
                                    v.refresh_system_speech_langs(cx);
                                })),
                        ),
                )
                .child(lang_pills)
                .child(
                    row()
                        .gap(ui.s(8.))
                        .flex_wrap()
                        .child(
                            ui.button("sys-speech-download", Variant::Outline, Size::Small)
                                .child(icon("download").size(ui.s(13.)))
                                .child("下载语音包 / 系统语音设置")
                                .on_click(|_, _, _| {
                                    oddly_core::system_speech::open_system_speech_settings();
                                }),
                        )
                        .child(
                            ui.button("sys-speech-privacy", Variant::Ghost, Size::Small)
                                .child(icon("shield-check").size(ui.s(13.)))
                                .child("语音隐私权限")
                                .on_click(|_, _, _| {
                                    oddly_core::system_speech::open_system_speech_privacy();
                                }),
                        ),
                );
        }

        for (i, f) in p.manifest.config_schema.iter().enumerate() {
            if let Some(input) = self.plugin_field_inputs.get(&f.key) {
                let req = if f.required { " *" } else { "" };
                let label = div()
                    .text_size(ui.fs(12.5))
                    .text_color(ui.subtle())
                    .child(format!("{}{req}", f.label));
                let input = div().flex_1().min_w_0().child(ui.input(
                    ("plugin-field", i),
                    input,
                    f.label.clone(),
                ));
                box_col = box_col.child(if compact {
                    column().gap(ui.s(4.)).child(label).child(input)
                } else {
                    row()
                        .gap(ui.s(12.))
                        .child(label.w(ui.s(136.)).flex_shrink_0())
                        .child(input)
                });
            }
        }

        let domains = if p.manifest.permissions.domains.is_empty() {
            "无外网权限".to_string()
        } else {
            p.manifest.permissions.domains.join(" · ")
        };
        let pid_save = p.manifest.id.clone();
        let pid_test = p.manifest.id.clone();
        let pid_close = p.manifest.id.clone();
        let test_status = hub.plugin_tests.get(&p.manifest.id);
        let test_busy = matches!(test_status, Some(AsyncStatus::Busy));
        let changed = self.plugin_config_changed(cx);
        let missing = p
            .manifest
            .missing_required_field(&self.collect_plugin_config(cx));
        box_col = box_col
            .child(
                row()
                    .gap(ui.s(8.))
                    .child(
                        icon("shield-check")
                            .size(ui.s(14.))
                            .text_color(ui.role("success")),
                    )
                    .child(
                        note(ui, format!("可访问的域名 · {domains}"))
                            .flex_1()
                            .min_w_0(),
                    ),
            )
            .when_some(missing.clone(), |col, missing| {
                col.child(note(ui, missing).text_color(ui.role("warning")))
            })
            .child(
                row()
                    .flex_wrap()
                    .justify_end()
                    .gap(ui.s(8.))
                    .child(
                        ui.button("cfg-test", Variant::Outline, Size::Small)
                            .disabled(
                                test_busy
                                    || missing.is_some()
                                    || (p.manifest.transport.requires_local_exec()
                                        && !p.approved_local_exec),
                            )
                            .child(if test_busy {
                                "检测中…"
                            } else if is_system_speech {
                                "测试引擎"
                            } else {
                                "测试连接"
                            })
                            .on_click(cx.listener(move |v, _, _, cx| {
                                let cfg = v.collect_plugin_config(cx);
                                let id = pid_test.clone();
                                v.hub
                                    .update(cx, |h, cx| h.run_plugin_test(id, Some(cfg), cx));
                            })),
                    )
                    .child(
                        ui.button("cfg-close", Variant::Ghost, Size::Small)
                            .child(if changed { "取消更改" } else { "关闭" })
                            .on_click(cx.listener(move |v, _, w, cx| {
                                v.close_plugin_config(cx);
                                v.locate_plugin(pid_close.clone(), w, cx);
                            })),
                    )
                    .child(
                        ui.primary_button("cfg-save", "保存配置")
                            .disabled(!changed || missing.is_some() || test_busy)
                            .on_click(cx.listener(move |v, _, _, cx| {
                                v.save_plugin_config(pid_save.clone(), cx);
                            })),
                    ),
            );
        if let Some(st) = test_status {
            match st {
                AsyncStatus::Idle => {}
                AsyncStatus::Busy => {
                    box_col = box_col.child(
                        row()
                            .gap(ui.s(8.))
                            .child(motion::qoder_thinking_matrix(
                                ui.primary(),
                                elapsed,
                                f32::from(ui.s(12.0)),
                                reduce,
                            ))
                            .child(div().text_size(ui.fs(12.)).text_color(ui.subtle()).child(
                                motion::qoder_shimmer_text(
                                    "cfg-test-busy",
                                    "正在探测连接与握手延迟…",
                                    ui,
                                    cx,
                                ),
                            )),
                    );
                }
                AsyncStatus::Ok(msg) => {
                    box_col = box_col.child(note(ui, msg.clone()).text_color(ui.role("success")));
                }
                AsyncStatus::Err(err) => {
                    box_col = box_col.child(note(ui, err.clone()).text_color(ui.role("error")));
                }
            }
        }
        box_col
    }
}
