use super::{note, section, title};
use crate::ui::settings::*;
use gpui_kit::SharedString;
use oddly_core::plugin::TransportSpec;

impl SettingsView {
    pub(in crate::ui::settings) fn add_plugins(
        &self,
        ui: QTheme,
        hub: &AppHub,
        cx: &Context<Self>,
    ) -> Div {
        let s = &hub.snapshot_settings;
        let import_blocked = hub.import_blocked();
        let index_loading = hub.is_index_loading();

        let mut body = column().pt(ui.s(12.)).gap(ui.s(12.)).child(
            row()
                .gap(ui.s(6.))
                .flex_wrap()
                .when(hub.pending_import.is_none(), |r| {
                    r.child(title(ui, "添加插件"))
                })
                .child(div().flex_1())
                .when(hub.pending_import.is_none(), |r| {
                    r.child(
                        ui.button("open-plugins-dir", Variant::Ghost, Size::Small)
                            .child(icon("folder-open").size(ui.s(13.)))
                            .child("插件目录")
                            .on_click(cx.listener(|v, _, _, cx| v.hub.read(cx).open_plugins_dir())),
                    )
                    .child(
                        ui.icon_button("rescan-plugins-dir", "refresh", "重新扫描插件目录")
                            .disabled(import_blocked)
                            .on_click(cx.listener(|v, _, _, cx| {
                                v.begin_plugin_import(cx, AppHub::rescan_plugins_dir)
                            })),
                    )
                }),
        );

        // 导入状态提示
        let elapsed = hub.anim_start.elapsed().as_secs_f32();
        let reduce = cx.reduce_motion();
        match &hub.plugin_import_status {
            ImportStatus::Busy => {
                body = body.child(
                    row()
                        .gap(ui.s(8.))
                        .px(ui.s(12.))
                        .py(ui.s(8.))
                        .rounded(ui.s(8.))
                        .bg(ui.role("primary-bg"))
                        .border_1()
                        .border_color(ui.role("primary-border"))
                        .child(motion::qoder_loader_comet(
                            ui.primary(),
                            elapsed,
                            f32::from(ui.s(15.0)),
                            reduce,
                        ))
                        .child(div().text_size(ui.fs(12.5)).text_color(ui.primary()).child(
                            motion::qoder_shimmer_text("plugin-import-busy", "正在导入…", ui, cx),
                        )),
                );
            }
            ImportStatus::Ok(msg, destination) => {
                let destination = destination.clone().filter(|dest| match dest {
                    ImportDestination::Installed(Some(id)) => {
                        find_plugin(&hub.plugins, id).is_some()
                    }
                    ImportDestination::Installed(None) => true,
                    ImportDestination::Source(url) => s.plugin_sources.contains(url),
                });
                let label = match &destination {
                    Some(ImportDestination::Installed(Some(id)))
                        if find_plugin(&hub.plugins, id)
                            .is_some_and(|p| !p.manifest.config_schema.is_empty()) =>
                    {
                        "配置插件"
                    }
                    Some(ImportDestination::Source(_)) => "查看插件源",
                    _ => "查看已安装",
                };
                body = body.child(
                    row()
                        .gap(ui.s(6.))
                        .px(ui.s(12.))
                        .py(ui.s(8.))
                        .rounded(ui.s(8.))
                        .bg(ui.role("success-bg"))
                        .text_color(ui.role("success"))
                        .text_size(ui.fs(12.5))
                        .child(icon("circle-check").size(ui.s(14.)))
                        .flex_wrap()
                        .child(div().flex_1().min_w(ui.s(160.)).child(msg.clone()))
                        .when_some(
                            destination.filter(|_| hub.pending_import.is_none()),
                            |r, destination| {
                                r.child(
                                    ui.button("import-follow-up", Variant::Ghost, Size::Small)
                                        .child(label)
                                        .on_click(cx.listener(move |v, _, w, cx| {
                                            v.follow_import_destination(destination.clone(), w, cx);
                                        })),
                                )
                            },
                        ),
                );
            }
            ImportStatus::Err(err) => {
                body = body.child(
                    row()
                        .gap(ui.s(6.))
                        .px(ui.s(12.))
                        .py(ui.s(8.))
                        .rounded(ui.s(8.))
                        .bg(ui.role("error-bg"))
                        .text_color(ui.role("error"))
                        .text_size(ui.fs(12.5))
                        .child(icon("alert-triangle").size(ui.s(14.)))
                        .child(div().flex_1().min_w_0().child(err.clone())),
                );
            }
            ImportStatus::Idle => {}
        }

        // 2. 安装前安全审查卡片
        if let Some(pending) = &hub.pending_import {
            let review_count = hub.pending_import_count();
            let review_e = self.review_ease(reduce);
            if review_count > 1 {
                let batch: Vec<_> = hub
                    .pending_import
                    .iter()
                    .chain(hub.pending_import_queue.iter())
                    .collect();
                let needs_exec = batch
                    .iter()
                    .any(|item| item.manifest.transport.requires_local_exec());
                let mut review = ui
                    .card()
                    .id("import-review-batch")
                    .p(ui.s(16.))
                    .mt(px((1.0 - review_e) * 6.0))
                    .opacity(0.3 + 0.7 * review_e)
                    .gap(ui.s(10.))
                    .border_color(ui.role("primary-border"))
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(format!("确认安装 {review_count} 个插件")),
                    )
                    .child(note(ui, "请核对整批插件及其权限。确认后一次安装。"));
                for item in &batch {
                    let manifest = &item.manifest;
                    let mut row = column()
                        .gap(ui.s(3.))
                        .p(ui.s(9.))
                        .rounded(ui.s(7.))
                        .bg(ui.role("bg-elevated"))
                        .child(
                            div()
                                .font_weight(FontWeight::MEDIUM)
                                .child(manifest.name.clone()),
                        )
                        .child(note(
                            ui,
                            format!(
                                "{} · v{} · {}",
                                manifest.id,
                                manifest.version,
                                manifest.transport.protocol_label()
                            ),
                        ));
                    if item.already_installed {
                        row = row.child(
                            note(ui, "将替换已安装的同名插件。").text_color(ui.role("warning")),
                        );
                    }
                    if let TransportSpec::WyomingStdio { command, args, .. } = &manifest.transport {
                        row = row.child(
                            note(
                                ui,
                                format!("将执行本地命令：{} {}", command, args.join(" ")),
                            )
                            .text_color(ui.role("warning")),
                        );
                        if manifest.transport.has_templated_command() {
                            row = row.child(
                                note(ui, "程序路径由配置决定。只填写可信的本机程序路径。")
                                    .text_color(ui.role("warning")),
                            );
                        }
                    } else if !manifest.permissions.domains.is_empty() {
                        row = row.child(note(
                            ui,
                            format!("允许访问：{}", manifest.permissions.domains.join(", ")),
                        ));
                    }
                    review = review.child(row);
                }
                if needs_exec {
                    review = review.child(note(
                        ui,
                        "获得授权的插件可以运行本地程序，子进程可自行联网。请仅安装可信插件。",
                    ));
                }
                let batch_key: Vec<_> = batch
                    .iter()
                    .map(|item| (item.manifest.id.clone(), item.sha256.clone()))
                    .collect();
                review = review.child(
                    row()
                        .gap(ui.s(8.))
                        .flex_wrap()
                        .justify_end()
                        .child(
                            ui.button("cancel-import-batch", Variant::Outline, Size::Medium)
                                .child("取消")
                                .on_click(cx.listener(|view, _, _, cx| {
                                    view.show_import_json = false;
                                    view.hub
                                        .update(cx, |hub, cx| hub.cancel_pending_import_batch(cx));
                                })),
                        )
                        .child(
                            ui.primary_button(
                                "confirm-import-batch",
                                if needs_exec {
                                    "授权并安装"
                                } else {
                                    "确认安装"
                                },
                            )
                            .on_click(cx.listener(
                                move |view, _, _, cx| {
                                    view.hub.update(cx, |hub, cx| {
                                        if hub
                                            .pending_import
                                            .iter()
                                            .chain(&hub.pending_import_queue)
                                            .map(|item| (&item.manifest.id, &item.sha256))
                                            .eq(batch_key.iter().map(|(id, sha)| (id, sha)))
                                        {
                                            hub.confirm_pending_import_batch(needs_exec, cx);
                                        }
                                    });
                                },
                            )),
                        ),
                );
                return body.child(review);
            }
            let m = &pending.manifest;
            let needs_exec = m.transport.requires_local_exec();
            let templated_cmd = m.transport.has_templated_command();
            let sha_short: String = pending.sha256.chars().take(16).collect();
            let mut domain_row = row().gap(ui.s(6.)).flex_wrap();
            if m.permissions.domains.is_empty() {
                domain_row = domain_row.child(ui.badge("未声明网络域名", Tone::Neutral));
            } else {
                for d in &m.permissions.domains {
                    domain_row = domain_row.child(ui.badge(d.clone(), Tone::Info));
                }
            }
            let mut review = ui
                .card()
                .p(ui.s(16.))
                .mt(px((1.0 - review_e) * 6.0))
                .opacity(0.3 + 0.7 * review_e)
                .gap(ui.s(10.))
                .border_color(ui.role("primary-border"))
                .child(
                    row()
                        .gap(ui.s(10.))
                        .child(render_provider_icon(ui, &m.icon_key(), 30.))
                        .child(
                            column()
                                .flex_1()
                                .min_w_0()
                                .child(
                                    row()
                                        .gap(ui.s(8.))
                                        .flex_wrap()
                                        .child(
                                            div()
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .child(format!("确认安装 {}", m.name)),
                                        )
                                        .child(ui.badge(format!("v{}", m.version), Tone::Neutral))
                                        .child(ui.badge(m.transport.protocol_label(), Tone::Info))
                                        .when(m.needs_login(), |r| {
                                            r.child(login_required_badge(ui))
                                        })
                                        .when(pending.already_installed, |r| {
                                            r.child(ui.badge("覆盖升级", Tone::Warning))
                                        }),
                                )
                                .child(note(
                                    ui,
                                    format!(
                                        "ID: {} · 来源: {} · SHA-256: {}…",
                                        m.id, pending.source_label, sha_short
                                    ),
                                )),
                        ),
                )
                .when(!m.description.is_empty(), |c| {
                    c.child(note(ui, m.description.clone()))
                })
                .child(
                    column()
                        .gap(ui.s(4.))
                        .child(
                            div()
                                .text_size(ui.fs(12.))
                                .font_weight(FontWeight::MEDIUM)
                                .child("允许访问的域名"),
                        )
                        .child(domain_row),
                );

            if let TransportSpec::WyomingStdio { command, args, .. } = &m.transport {
                review = review.child(
                    column()
                        .p(ui.s(10.))
                        .gap(ui.s(6.))
                        .rounded(ui.s(8.))
                        .bg(ui.role("warning-bg"))
                        .child(
                            row()
                                .gap(ui.s(6.))
                                .text_color(ui.role("warning"))
                                .child(icon("alert-triangle").size(ui.s(14.)))
                                .child(div().font_weight(FontWeight::MEDIUM).child(format!(
                                    "将执行本地命令 `{} {}`",
                                    command,
                                    args.join(" ")
                                ))),
                        )
                        .when(templated_cmd, |col| {
                            col.child(
                                row()
                                    .gap(ui.s(6.))
                                    .px(ui.s(8.))
                                    .py(ui.s(5.))
                                    .rounded(ui.s(6.))
                                    .bg(ui.role("error-bg"))
                                    .text_color(ui.role("error"))
                                    .text_size(ui.fs(12.))
                                    .child(icon("shield-off").size(ui.s(13.)))
                                    .child("程序路径由配置决定。只填写可信的本机程序路径。"),
                            )
                        })
                        .child(note(ui, "子进程可自行联网，请仅授权可信程序。")),
                );
            }

            if self.show_import_json {
                let drawer_e = self.drawer_ease(reduce);
                review = review.child(
                    div()
                        .id("import-raw-json")
                        .p(ui.s(10.))
                        .mt(px((1.0 - drawer_e) * 4.0))
                        .max_h(ui.s(260.))
                        .overflow_y_scroll()
                        .opacity(0.35 + 0.65 * drawer_e)
                        .rounded(ui.s(8.))
                        .bg(ui.role("bg-elevated"))
                        .border_1()
                        .border_color(ui.border())
                        .text_size(ui.fs(11.5))
                        .line_height(ui.fs(17.))
                        .text_color(ui.subtle())
                        .child(pending.raw_json.clone()),
                );
            }

            let pending_key = (m.id.clone(), pending.sha256.clone());
            review = review.child(
                row()
                    .gap(ui.s(8.))
                    .flex_wrap()
                    .child(
                        ui.button("toggle-import-json", Variant::Ghost, Size::Small)
                            .child(icon("code").size(ui.s(13.)))
                            .child(if self.show_import_json {
                                "收起源码"
                            } else {
                                "查看原始清单"
                            })
                            .on_click(cx.listener(|v, _, _, cx| {
                                v.show_import_json = !v.show_import_json;
                                v.drawer_anim_start = std::time::Instant::now();
                                cx.notify();
                            })),
                    )
                    .child(div().flex_1())
                    .child(
                        ui.button("cancel-import", Variant::Outline, Size::Medium)
                            .child("取消安装")
                            .on_click(cx.listener(|v, _, _, cx| {
                                v.show_import_json = false;
                                v.hub.update(cx, |h, cx| h.cancel_pending_import(cx));
                            })),
                    )
                    .child(
                        ui.primary_button(
                            "confirm-import",
                            if needs_exec {
                                "授权并安装"
                            } else {
                                "确认安装"
                            },
                        )
                        .on_click(cx.listener(move |v, _, _, cx| {
                            v.hub.update(cx, |h, cx| {
                                if h.pending_import.as_ref().is_some_and(|p| {
                                    p.manifest.id == pending_key.0 && p.sha256 == pending_key.1
                                }) && h.pending_import_queue.is_empty()
                                {
                                    h.confirm_pending_import(needs_exec, cx);
                                }
                            });
                        })),
                    ),
            );
            return body.child(review.id("import-review"));
        }

        let endpoint = ui
            .card()
            .p(ui.s(12.))
            .gap(ui.s(8.))
            .child(section(ui, "OpenAI 兼容接口").mt(px(0.)))
            .child(
                row()
                    .gap(ui.s(8.))
                    .child(div().flex_1().min_w_0().child(ui.input(
                        "plugin-endpoint-input",
                        &self.plugin_endpoint_input,
                        "完整转写地址",
                    )))
                    .child(
                        ui.button("preview-plugin-endpoint", Variant::Outline, Size::Medium)
                            .child("创建")
                            .disabled(
                                import_blocked
                                    || self
                                        .plugin_endpoint_input
                                        .read(cx)
                                        .value()
                                        .trim()
                                        .is_empty(),
                            )
                            .on_click(cx.listener(|v, _, _, cx| v.submit_plugin_endpoint(cx))),
                    ),
            );
        let import = ui
            .card()
            .id("local-plugin-dropzone")
            .p(ui.s(12.))
            .gap(ui.s(8.))
            .child(section(ui, "导入插件").mt(px(0.)))
            .child(
                row()
                    .gap(ui.s(8.))
                    .child(div().flex_1().min_w_0().child(ui.input(
                        "plugin-url-input",
                        &self.plugin_url_input,
                        "插件链接、订阅地址或本地路径",
                    )))
                    .child(
                        ui.button("import-plugin-url", Variant::Outline, Size::Medium)
                            .child("导入")
                            .disabled(
                                import_blocked
                                    || self.plugin_url_input.read(cx).value().trim().is_empty(),
                            )
                            .on_click(cx.listener(|v, _, _, cx| v.submit_plugin_url(cx))),
                    ),
            )
            .child(
                row()
                    .gap(ui.s(8.))
                    .flex_wrap()
                    .child(
                        ui.button("import-plugin-file", Variant::Outline, Size::Small)
                            .disabled(import_blocked)
                            .child(icon("upload").size(ui.s(13.)))
                            .child("选择文件")
                            .on_click(cx.listener(|v, _, _, cx| {
                                v.begin_plugin_import(cx, AppHub::import_plugin_from_file)
                            })),
                    )
                    .child(note(ui, "支持拖入清单、文件夹或 ZIP 压缩包")),
            );
        body = body.child(import).child(endpoint);

        // 插件源列表
        if s.plugin_sources.is_empty() {
            return body;
        }
        body = body.child(
            row()
                .mt(ui.s(6.))
                .gap(ui.s(8.))
                .child(section(ui, "已订阅插件源").mt(px(0.)))
                .child(div().flex_1())
                .child(
                    ui.button("refresh-sources", Variant::Ghost, Size::Small)
                        .disabled(index_loading)
                        .child(if index_loading {
                            motion::qoder_loader_comet(
                                ui.primary(),
                                elapsed,
                                f32::from(ui.s(13.0)),
                                reduce,
                            )
                            .into_any_element()
                        } else {
                            icon("refresh").size(ui.s(13.)).into_any_element()
                        })
                        .child(if index_loading {
                            "刷新中…"
                        } else {
                            "全部刷新"
                        })
                        .on_click(cx.listener(|v, _, _, cx| {
                            v.hub.update(cx, |h, cx| h.refresh_all_plugin_sources(cx));
                        })),
                ),
        );

        for (si, src_url) in s.plugin_sources.iter().enumerate() {
            let u_ref = src_url.clone();
            let loading = hub.plugin_index_loading_urls.contains(src_url);
            let u_del = src_url.clone();
            let mut src_card = ui.card().p(ui.s(14.)).gap(ui.s(8.)).child(
                row()
                    .gap(ui.s(8.))
                    .child(icon("link").size(ui.s(14.)).text_color(ui.primary()))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_weight(FontWeight::MEDIUM)
                            .child(src_url.clone()),
                    )
                    .child(
                        ui.icon_button(("src-refresh", si), "refresh", "刷新此源")
                            .disabled(loading)
                            .on_click(cx.listener(move |v, _, _, cx| {
                                let u = u_ref.clone();
                                v.hub.update(cx, |h, cx| h.fetch_plugin_source(u, cx));
                            })),
                    )
                    .child(
                        ui.icon_button(("src-del", si), "trash", "移除订阅源")
                            .on_click(cx.listener(move |v, _, _, cx| {
                                v.selected_index_plugins.remove(&u_del);
                                v.hub.update(cx, |h, cx| h.remove_plugin_source(&u_del, cx));
                            })),
                    ),
            );
            match hub.plugin_indices.get(src_url) {
                Some(Ok(idx)) => {
                    let selection = self.selected_index_plugins.get(src_url);
                    let selected = |id: &String| selection.is_some_and(|ids| ids.contains(id));
                    if !idx.description.is_empty() {
                        src_card =
                            src_card.child(note(ui, format!("{} — {}", idx.name, idx.description)));
                    }
                    let uninstalled_entries: Vec<_> = idx
                        .plugins
                        .iter()
                        .filter(|e| find_plugin(&hub.plugins, &e.id).is_none())
                        .cloned()
                        .collect();
                    let selected_entries: Vec<_> = uninstalled_entries
                        .iter()
                        .filter(|e| selected(&e.id))
                        .cloned()
                        .collect();
                    let batch_targets = if !selected_entries.is_empty() {
                        selected_entries.clone()
                    } else {
                        uninstalled_entries.clone()
                    };
                    let all_selected = !uninstalled_entries.is_empty()
                        && uninstalled_entries.iter().all(|e| selected(&e.id));
                    let toggle_ids: Vec<String> =
                        uninstalled_entries.iter().map(|e| e.id.clone()).collect();
                    let toggle_source = src_url.clone();
                    let batch_source = src_url.clone();
                    let batch_label = if !selected_entries.is_empty() {
                        format!("安装所选 ({})", selected_entries.len())
                    } else {
                        format!("安装全部 ({})", uninstalled_entries.len())
                    };
                    src_card = src_card.child(
                        row()
                            .gap(ui.s(8.))
                            .flex_wrap()
                            .pt(ui.s(2.))
                            .child(
                                ui.button(("src-sel-all", si), Variant::Ghost, Size::Small)
                                    .disabled(import_blocked || uninstalled_entries.is_empty())
                                    .child(if all_selected {
                                        "取消全选"
                                    } else {
                                        "全选未安装"
                                    })
                                    .on_click(cx.listener(move |v, _, _, cx| {
                                        let selection = v
                                            .selected_index_plugins
                                            .entry(toggle_source.clone())
                                            .or_default();
                                        if all_selected {
                                            for id in &toggle_ids {
                                                selection.remove(id);
                                            }
                                        } else {
                                            for id in &toggle_ids {
                                                selection.insert(id.clone());
                                            }
                                        }
                                        cx.notify();
                                    })),
                            )
                            .child(div().flex_1())
                            .child(
                                ui.primary_button(("src-batch-install", si), batch_label)
                                    .disabled(import_blocked || batch_targets.is_empty())
                                    .on_click(cx.listener(move |v, _, _, cx| {
                                        let targets = batch_targets.clone();
                                        v.selected_index_plugins.remove(&batch_source);
                                        v.begin_plugin_import(cx, |h, cx| {
                                            h.install_plugins_batch(targets, cx)
                                        });
                                    })),
                            ),
                    );

                    for (pi, entry) in idx.plugins.iter().enumerate() {
                        let installed_plugin = find_plugin(&hub.plugins, &entry.id);
                        let installed = installed_plugin.is_some();
                        let entry_icon_key = installed_plugin
                            .map(|p| p.manifest.icon_key())
                            .unwrap_or_else(|| entry.icon_key());
                        let checked = !installed && selected(&entry.id);
                        let entry_id = entry.id.clone();
                        let entry_source = src_url.clone();
                        let install_entry = entry.clone();
                        let chk_id = SharedString::from(format!("src-chk-{si}-{pi}"));
                        let install_id = SharedString::from(format!("src-install-{si}-{pi}"));
                        src_card = src_card.child(
                            row()
                                .gap(ui.s(10.))
                                .py(ui.s(6.))
                                .border_t_1()
                                .border_color(ui.role("border-quaternary"))
                                .child(
                                    ui.button(
                                        chk_id,
                                        if checked {
                                            Variant::Secondary
                                        } else {
                                            Variant::Outline
                                        },
                                        Size::Small,
                                    )
                                    .w(ui.s(26.))
                                    .px(px(0.))
                                    .disabled(installed || import_blocked)
                                    .accessibility_label(format!(
                                        "选择 {} 进行批量安装",
                                        entry.name
                                    ))
                                    .aria_selected(checked)
                                    .child(
                                        icon(if checked { "check" } else { "plus" })
                                            .size(ui.s(12.)),
                                    )
                                    .on_click(cx.listener(
                                        move |v, _, _, cx| {
                                            let selection = v
                                                .selected_index_plugins
                                                .entry(entry_source.clone())
                                                .or_default();
                                            if !selection.remove(&entry_id) {
                                                selection.insert(entry_id.clone());
                                            }
                                            cx.notify();
                                        },
                                    )),
                                )
                                .child(render_provider_icon(ui, &entry_icon_key, 24.))
                                .child(
                                    column()
                                        .flex_1()
                                        .min_w_0()
                                        .child(
                                            row()
                                                .gap(ui.s(6.))
                                                .flex_wrap()
                                                .child(entry.name.clone())
                                                .child(note(ui, format!("v{}", entry.version)))
                                                .when(entry.needs_login(), |r| {
                                                    r.child(login_required_badge(ui))
                                                })
                                                .when(installed, |r| {
                                                    r.child(ui.badge("已安装", Tone::Success))
                                                }),
                                        )
                                        .when(!entry.protocol.is_empty(), |c| {
                                            c.child(note(ui, entry.protocol.clone()).truncate())
                                        }),
                                )
                                .child(
                                    ui.button(
                                        install_id,
                                        if installed {
                                            Variant::Ghost
                                        } else {
                                            Variant::Outline
                                        },
                                        Size::Small,
                                    )
                                    .disabled(import_blocked)
                                    .child(if installed { "查看更新" } else { "查看" })
                                    .on_click(cx.listener(
                                        move |v, _, _, cx| {
                                            let selected = install_entry.clone();
                                            v.begin_plugin_import(cx, |h, cx| {
                                                h.import_plugin_from_index(selected, cx)
                                            });
                                        },
                                    )),
                                ),
                        );
                    }
                }
                Some(Err(err)) => {
                    src_card = src_card.child(note(ui, err.clone()).text_color(ui.role("error")));
                }
                None => {
                    src_card = src_card.child(note(
                        ui,
                        if loading {
                            "正在刷新插件源…"
                        } else {
                            "点击刷新获取此源的插件目录。"
                        },
                    ));
                }
            }
            body = body.child(src_card.id(("plugin-source", si)).when(
                self.revealed_source.as_ref() == Some(src_url),
                |card| {
                    card.anchor_scroll(Some(self.source_anchor.clone()))
                        .border_color(ui.role("primary-border"))
                },
            ));
        }

        body
    }
}
