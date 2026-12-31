use super::{note, setting, settings_divider, settings_group, title};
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
        let plugins: Vec<_> = s
            .ordered_plugins(&hub.plugins)
            .into_iter()
            .map(|p| (p, s.plugin_unavailable_reason(p)))
            .collect();
        let ready_count = plugins
            .iter()
            .filter(|(_, reason)| reason.is_none())
            .count();
        let review_count = hub.pending_import_count();
        let add_label = if review_count > 0 {
            format!("待确认安装 ({review_count})")
        } else {
            "添加插件".into()
        };
        let body = column()
            .pt(ui.s(12.))
            .gap(ui.s(12.))
            .child(
                row()
                    .flex_wrap()
                    .gap(ui.s(8.))
                    .justify_between()
                    .child(title(ui, "已安装插件"))
                    .child(
                        ui.primary_button("installed-add", add_label)
                            .child(icon("plus").size(ui.s(14.)))
                            .on_click(cx.listener(|v, _, _, cx| v.go(AddPlugins, cx))),
                    ),
            )
            .child(note(ui, "可直接拖入插件清单、文件夹或 ZIP 压缩包。"));
        if hub.plugins.is_empty() {
            return body.child(ui.empty(
                "puzzle",
                "还没有语音插件",
                "添加插件后，即可在这里配置并选用。",
            ));
        }

        let mode_hint = if multi {
            format!("已选择 {} 个插件", s.multi.len())
        } else if ready_count >= 2 {
            "同一段录音会发送给所有选中的插件。".into()
        } else {
            "至少需要 2 个已配置的插件。".into()
        };
        let body = body.child(settings_group(
            ui,
            [setting(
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
            )],
        ));
        let mut items = Vec::with_capacity(plugins.len());
        for (p, unavailable) in plugins {
            let pid = &p.manifest.id;
            let selected = if multi {
                s.multi.contains(pid)
            } else {
                &s.channel == pid
            };
            let has_schema = !p.manifest.config_schema.is_empty();
            let bulk_selected = self.selected_installed_plugins.contains(pid);
            let editing_here = self.editing_plugin.as_ref() == Some(pid);
            let confirming =
                matches!(&self.confirm, Some(ConfirmAction::UninstallPlugin(id)) if id == pid);

            let meta = unavailable
                .clone()
                .unwrap_or_else(|| p.manifest.transport.protocol_label().into());
            let name_and_status = column()
                .flex_1()
                .min_w_0()
                .gap(ui.s(2.))
                .child(
                    div()
                        .font_weight(FontWeight::MEDIUM)
                        .truncate()
                        .child(p.manifest.name.clone()),
                )
                .child(
                    row()
                        .gap(ui.s(6.))
                        .flex_wrap()
                        .child(note(ui, meta).when(unavailable.is_some(), |text| {
                            text.text_color(ui.role("warning"))
                        }))
                        .when(p.manifest.needs_login(), |r| {
                            r.child(login_required_badge(ui))
                        }),
                );
            let mut actions = row().gap(ui.s(6.)).flex_wrap().justify_end();
            {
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
                    .child(if editing_here {
                        "收起"
                    } else if has_schema {
                        "配置"
                    } else {
                        "详情"
                    })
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
            if multi && (selected || unavailable.is_none()) {
                let locked = selected && s.multi.len() <= 2;
                let label = if locked {
                    format!("{}，至少需保留两个选中项", p.manifest.name)
                } else {
                    format!("让 {} 参与多渠道识别", p.manifest.name)
                };
                let hub_ent = self.hub.clone();
                let id = pid.clone();
                actions = actions.child(
                    row().gap(ui.s(5.)).child(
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
            } else if !multi && selected {
                actions = actions.child(ui.badge("当前", Tone::Info));
            } else if !multi && unavailable.is_none() {
                let id = pid.clone();
                actions = actions.child(
                    ui.button(format!("use-plugin-{pid}"), Variant::Outline, Size::Small)
                        .accessibility_label(format!("使用 {} 听写", p.manifest.name))
                        .child("选用")
                        .on_click(cx.listener(move |v, _, _, cx| v.use_channel(id.clone(), cx))),
                );
            }

            let content = row()
                .gap(ui.s(10.))
                .when(!p.builtin, |r| {
                    let id = pid.clone();
                    let owner = cx.weak_entity();
                    r.child(
                        gpui_kit::component::checkbox::Checkbox::new(format!(
                            "plugin-select-{pid}"
                        ))
                        .checked(bulk_selected)
                        .accessibility_label(format!("选择卸载 {}", p.manifest.name))
                        .on_change(move |checked, _, cx| {
                            let _ = owner.update(cx, |view, cx| {
                                if *checked {
                                    view.selected_installed_plugins.insert(id.clone());
                                } else {
                                    view.selected_installed_plugins.remove(&id);
                                }
                                if matches!(view.confirm, Some(ConfirmAction::UninstallPlugins(_)))
                                {
                                    view.confirm = None;
                                }
                                cx.notify();
                            });
                        }),
                    )
                })
                .child(render_provider_icon(ui, &p.manifest.icon_key(), 28.))
                .child(name_and_status);
            let line = row()
                .min_h(ui.ctrl_h(44., 13.))
                .gap(ui.s(12.))
                .py(ui.s(14.));
            let line = if compact {
                line.flex_col()
                    .items_stretch()
                    .gap(ui.s(6.))
                    .child(content)
                    .child(actions)
            } else {
                line.child(content.flex_1().min_w_0())
                    .child(actions.flex_shrink_0())
            };
            let mut item = column().child(line.id(format!("plugin-row-{pid}")).when(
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
                item = item.child(settings_divider(ui, "uninstall-divider")).child(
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
                item = item
                    .child(settings_divider(ui, "plugin-config-divider"))
                    .child(
                        column()
                            .id("plugin-config-drawer")
                            .anchor_scroll(Some(self.editing_anchor.clone()))
                            .child(self.plugin_config_drawer(
                                ui,
                                hub,
                                p,
                                unavailable.as_deref(),
                                compact,
                                cx,
                            )),
                    );
            }
            items.push(item);
        }

        body.child(settings_group(ui, items).id("installed-plugin-list"))
    }

    pub(in crate::ui::settings) fn batch_uninstall_controls(
        &self,
        ui: QTheme,
        hub: &AppHub,
        cx: &Context<Self>,
    ) -> Div {
        let footer = row()
            .flex_shrink_0()
            .flex_wrap()
            .gap(ui.s(8.))
            .items_center()
            .px(ui.s(16.))
            .py(ui.s(8.))
            .border_t_1()
            .border_color(ui.border());
        if let Some(ConfirmAction::UninstallPlugins(items)) = &self.confirm {
            let captured = items.clone();
            return footer
                .bg(ui.role("warning-bg"))
                .child(note(
                    ui,
                    format!("将删除这 {} 个插件及其配置。", items.len()),
                ))
                .child(div().flex_1())
                .child(
                    ui.button("uninstall-batch-cancel", Variant::Ghost, Size::Small)
                        .child("取消")
                        .on_click(cx.listener(|view, _, _, cx| {
                            view.confirm = None;
                            cx.notify();
                        })),
                )
                .child(
                    ui.button("uninstall-batch-confirm", Variant::Danger, Size::Small)
                        .child(format!("确认卸载 {} 个", items.len()))
                        .on_click(cx.listener(move |view, _, _, cx| {
                            let (failed_ids, errors) = view.hub.update(cx, |hub, cx| {
                                captured
                                    .iter()
                                    .filter_map(|(id, name)| {
                                        hub.uninstall_plugin(id, cx)
                                            .err()
                                            .map(|error| (id.clone(), format!("{name}：{error}")))
                                    })
                                    .unzip::<_, _, BTreeSet<_>, Vec<_>>()
                            });
                            let success = captured.len() - errors.len();
                            view.selected_installed_plugins = failed_ids;
                            view.confirm = None;
                            view.toast(
                                if errors.is_empty() {
                                    format!("已卸载 {success} 个插件")
                                } else {
                                    format!(
                                        "已卸载 {success} 个，失败 {} 个：{}",
                                        errors.len(),
                                        errors.join("；")
                                    )
                                },
                                cx,
                            );
                        })),
                );
        }
        let selected = hub
            .plugins
            .iter()
            .filter(|p| !p.builtin && self.selected_installed_plugins.contains(&p.manifest.id))
            .map(|p| (p.manifest.id.clone(), p.manifest.name.clone()))
            .collect::<Vec<_>>();
        footer
            .child(note(ui, format!("已选 {} 个插件", selected.len())))
            .child(div().flex_1())
            .child(
                ui.button("uninstall-selected", Variant::Danger, Size::Small)
                    .child("卸载已选")
                    .disabled(selected.is_empty())
                    .on_click(cx.listener(move |view, _, _, cx| {
                        view.confirm = Some(ConfirmAction::UninstallPlugins(selected.clone()));
                        cx.notify();
                    })),
            )
    }

    fn plugin_config_drawer(
        &self,
        ui: QTheme,
        hub: &AppHub,
        p: &InstalledPlugin,
        row_status: Option<&str>,
        compact: bool,
        cx: &Context<Self>,
    ) -> Div {
        let drawer_e = self.drawer_ease(cx.reduce_motion());
        let mut box_col = column()
            .pt(px(f32::from(ui.s(14.)) + (1.0 - drawer_e) * 5.0))
            .pb(ui.s(14.))
            .gap(ui.s(10.))
            .opacity(0.35 + 0.65 * drawer_e);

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
        let browser = matches!(p.manifest.transport, TransportSpec::WebSpeech { .. });
        let connected = browser && oddly_core::plugin::browser::connected();
        if browser {
            box_col = box_col.child(
                row()
                    .gap(ui.s(8.))
                    .flex_wrap()
                    .child(
                        ui.button("cfg-browser", Variant::Outline, Size::Small)
                            .child(if connected {
                                "断开浏览器"
                            } else {
                                "连接浏览器"
                            })
                            .on_click(cx.listener(|v, _, _, cx| {
                                v.hub.update(cx, |h, cx| h.toggle_browser(cx))
                            })),
                    )
                    .child(note(
                        ui,
                        if connected {
                            "已连接"
                        } else {
                            "请在浏览器中同意连接"
                        },
                    )),
            );
        }
        if is_system_speech {
            #[cfg(windows)]
            {
                box_col = box_col.child(note(ui, "使用 Windows SAPI 5 离线听写。请在「已安装语言」中选择与口述一致的语音包。专有名词和中英混说容易误识别，可搭配其他渠道对照。"));
            }
            let current_lang = self
                .plugin_field_inputs
                .get("language")
                .map(|e| e.read(cx).value().trim().to_string())
                .unwrap_or_default();
            let languages: Vec<_> = std::iter::once((String::new(), "系统默认".into()))
                .chain(
                    self.system_speech_langs
                        .iter()
                        .map(|lang| (lang.tag.clone(), format!("{} ({})", lang.name, lang.tag))),
                )
                .collect();
            let owner = cx.weak_entity();
            let language_menu = MenuButton::new("system-language-menu")
                .label("已安装语言")
                .dropdown_caret(true)
                .h(ui.ctrl_h(28., 13.))
                .px(ui.s(12.))
                .text_size(ui.fs(13.))
                .border_color(ui.border())
                .text_color(ui.text())
                .dropdown_menu(move |mut menu, _, _| {
                    for (tag, label) in &languages {
                        let selected = current_lang.eq_ignore_ascii_case(tag);
                        let tag = tag.clone();
                        let owner = owner.clone();
                        menu = menu.item(
                            PopupMenuItem::new(label.clone())
                                .checked(selected)
                                .on_click(move |_, w, cx| {
                                    let _ = owner.update(cx, |v, cx| {
                                        v.set_system_speech_language(tag.clone(), w, cx)
                                    });
                                }),
                        );
                    }
                    menu
                });
            box_col = box_col
                .child(
                    row().gap(ui.s(8.)).flex_wrap().child(language_menu).child(
                        ui.icon_button("sys-lang-refresh", "refresh", "刷新语言包")
                            .on_click(cx.listener(|v, _, _, cx| {
                                v.refresh_system_speech_langs(cx);
                            })),
                    ),
                )
                .child(
                    row()
                        .gap(ui.s(8.))
                        .flex_wrap()
                        .child(
                            ui.button("sys-speech-download", Variant::Outline, Size::Small)
                                .child(icon("download").size(ui.s(13.)))
                                .child("管理语音包")
                                .on_click(|_, _, _| {
                                    oddly_core::system_speech::open_system_speech_settings();
                                }),
                        )
                        .child(
                            ui.button("sys-speech-privacy", Variant::Ghost, Size::Small)
                                .child(icon("shield-check").size(ui.s(13.)))
                                .child("隐私设置")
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
                if f.field_type == ConfigFieldType::Boolean {
                    let on = input.read(cx).value().as_ref() == "true";
                    let field = input.clone();
                    let switch = ui
                        .switch_with_state(
                            ("plugin-switch", i),
                            f.label.clone(),
                            SwitchSize::Small,
                            on,
                            false,
                        )
                        .on_change(move |checked, _, w, cx| {
                            field.update(cx, |st, cx| st.set_value(checked.to_string(), w, cx));
                        });
                    box_col = box_col.child(
                        row()
                            .gap(ui.s(12.))
                            .flex_wrap()
                            .child(label.w(ui.s(136.)).flex_shrink_0())
                            .child(switch)
                            .when(browser, |r| {
                                r.child(note(
                                    ui,
                                    if on {
                                        "保存后仅用浏览器离线包，可用“测试引擎”检查。"
                                    } else {
                                        "浏览器可能将音频发送给在线语音服务。"
                                    },
                                ))
                            }),
                    );
                    continue;
                }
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
            .when(
                !p.builtin || p.manifest.transport.requires_local_exec(),
                |c| {
                    c.child(note(
                        ui,
                        format!(
                            "v{} · {}",
                            p.manifest.version,
                            p.manifest.transport.protocol_label()
                        ),
                    ))
                },
            )
            .when_some(
                missing.clone().filter(|m| Some(m.as_str()) != row_status),
                |col, missing| col.child(note(ui, missing).text_color(ui.role("warning"))),
            )
            .child(
                row()
                    .flex_wrap()
                    .justify_end()
                    .gap(ui.s(8.))
                    .child(
                        ui.button("cfg-test", Variant::Outline, Size::Small)
                            .disabled(
                                test_busy
                                    || (browser && !connected)
                                    || missing.is_some()
                                    || (p.manifest.transport.requires_local_exec()
                                        && !p.approved_local_exec),
                            )
                            .child(if test_busy {
                                "检测中…"
                            } else if is_system_speech
                                || (browser
                                    && self
                                        .plugin_field_inputs
                                        .get("localOnly")
                                        .is_some_and(|v| v.read(cx).value().as_ref() == "true"))
                            {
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
                    .when(!p.manifest.config_schema.is_empty(), |r| {
                        r.child(
                            ui.primary_button("cfg-save", "保存配置")
                                .disabled(!changed || missing.is_some() || test_busy)
                                .on_click(cx.listener(move |v, _, _, cx| {
                                    v.save_plugin_config(pid_save.clone(), cx);
                                })),
                        )
                    }),
            );
        if let Some(st) = test_status {
            match st {
                AsyncStatus::Idle | AsyncStatus::Busy => {}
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
