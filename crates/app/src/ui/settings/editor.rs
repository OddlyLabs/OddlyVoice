use super::*;
use crate::settings::provider_short;
use crate::ui::motion::{lerp_hsla, qoder_mic_badge, qoder_shimmer_text, qoder_thinking_matrix};
use crate::ui::waveform::qoder_live_waveform;
use gpui_kit::base::Disableable;
use std::time::Instant;

impl SettingsView {
    pub(super) fn new_draft(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.hub.read(cx).draft_active {
            self.toast("请先结束当前听写", cx);
            return;
        }
        let empty = self.draft.read(cx).value().is_empty();
        if self.page() != Draft {
            self.go(Draft, cx);
        }
        if self.page() != Draft {
            return;
        }
        if !empty && self.confirm != Some(ConfirmAction::NewDraft) {
            self.confirm = Some(ConfirmAction::NewDraft);
            cx.notify();
            return;
        }
        self.confirm = None;
        self.draft.update(cx, |d, cx| {
            d.set_value("", w, cx);
            d.focus(w, cx);
        });
        cx.notify();
    }

    fn draft_channel_picker(
        &self,
        ui: QTheme,
        hub: &AppHub,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let s = &hub.snapshot_settings;
        let active = s.channel.clone();
        let owner = cx.weak_entity();
        let choices = s
            .ordered_plugins(&hub.plugins)
            .into_iter()
            .map(|p| {
                (
                    p.manifest.id.clone(),
                    p.manifest.name.clone(),
                    s.plugin_unavailable_reason(p),
                    !p.manifest.config_schema.is_empty(),
                )
            })
            .collect::<Vec<_>>();
        let ready = choices
            .iter()
            .filter(|(_, _, reason, _)| reason.is_none())
            .count();
        MenuButton::new("draft-channel")
            .ghost()
            .px(ui.s(6.))
            .h(ui.ctrl_h(34., 13.))
            .flex_1()
            .min_w_0()
            .max_w(ui.s(244.))
            .accessibility_label("切换听写渠道")
            .tooltip("切换听写渠道")
            .disabled(hub.draft_active)
            .child(render_provider_icon(
                ui,
                &provider_icon(&hub.plugins, &active),
                17.,
            ))
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .child(provider_short(&hub.plugins, &active)),
            )
            .when(provider_needs_login(&hub.plugins, &active), |b| {
                b.child(login_required_badge(ui))
            })
            .dropdown_caret(true)
            .dropdown_menu(move |mut menu, _, _| {
                menu = menu.max_h(ui.s(360.));
                for (id, name, reason, can_configure) in &choices {
                    let selected = id == &active;
                    let owner = owner.clone();
                    let id = id.clone();
                    let needs_config = reason.is_some();
                    let can_configure = *can_configure;
                    let label = if let Some(reason) = reason {
                        format!("{name} · {reason}")
                    } else {
                        name.clone()
                    };
                    menu = menu.item(PopupMenuItem::new(label).checked(selected).on_click(
                        move |_, w, cx| {
                            let _ = owner.update(cx, |v, cx| {
                                if needs_config && can_configure {
                                    v.open_plugin_config(id.clone(), w, cx);
                                } else if needs_config {
                                    v.locate_plugin(id.clone(), w, cx);
                                } else {
                                    v.use_channel(id.clone(), cx);
                                }
                            });
                        },
                    ));
                }
                let multi_owner = owner.clone();
                let manage_owner = owner.clone();
                menu.separator()
                    .item(
                        PopupMenuItem::new("多渠道识别")
                            .checked(active == MULTI_CHANNEL)
                            .on_click(move |_, _, cx| {
                                let _ = multi_owner.update(cx, |v, cx| {
                                    if ready >= 2 {
                                        v.set_multi_channel(true, cx);
                                    } else {
                                        v.go(InstalledPlugins, cx);
                                    }
                                });
                            }),
                    )
                    .separator()
                    .item(
                        PopupMenuItem::new("管理语音插件…").on_click(move |_, _, cx| {
                            let _ = manage_owner.update(cx, |v, cx| v.go(InstalledPlugins, cx));
                        }),
                    )
            })
    }

    pub(super) fn editor(&self, ui: QTheme, hub: &AppHub, w: &Window, cx: &Context<Self>) -> Div {
        let s = &hub.snapshot_settings;
        let chars = self.draft.read(cx).value().chars().count();
        let recording = hub.draft_active && (hub.hud.kind == HudKind::Listen || hub.pick.recording);
        let waiting = hub.draft_active && !recording;
        let channel_issue = if s.is_multi() {
            (!hub.plugins.iter().any(|p| {
                s.multi.contains(&p.manifest.id) && s.plugin_unavailable_reason(p).is_none()
            }))
            .then(|| "所选渠道均不可用，请先配置语音插件。".into())
        } else if let Some(plugin) = find_plugin(&hub.plugins, &s.channel) {
            s.plugin_unavailable_reason(plugin)
        } else {
            Some("当前渠道未安装".into())
        };
        let compact = w.viewport_size().height < px(650.);
        let kbd = |key: String| {
            div()
                .min_h(ui.ctrl_h(22., 12.))
                .flex()
                .items_center()
                .rounded(ui.s(5.))
                .bg(ui.role("fill-tertiary"))
                .border_1()
                .border_color(ui.border())
                .text_color(ui.subtle())
                .px(ui.s(6.))
                .text_size(ui.fs(12.))
                .line_height(ui.fs(14.))
                .child(key)
        };
        // 锁定提示栏高度，确保左侧切换暂停/启用快捷键时右侧输入卡片 0px 上下跳动
        let mut keys = row()
            .h(ui.ctrl_h(24., 12.))
            .flex_shrink_0()
            .gap(ui.s(6.))
            .mt(ui.s(7.))
            .text_color(ui.subtle());
        if hub.paused {
            keys = keys.child(
                row()
                    .min_h(ui.ctrl_h(22., 12.))
                    .px(ui.s(9.))
                    .gap(ui.s(5.))
                    .rounded_full()
                    .bg(ui.role("warning-bg"))
                    .text_color(ui.role("warning"))
                    .text_size(ui.fs(12.))
                    .line_height(ui.fs(14.))
                    .child(icon("alert-triangle").size(ui.s(12.)))
                    .child("全局快捷键已暂停"),
            );
        } else {
            keys = keys.child("长按").child(kbd(s.hold_name())).child("说话");
            if let Some(tap) = &s.tap_shortcut {
                keys = keys
                    .child("或点按")
                    .child(kbd(tap.title()))
                    .child("开始听写");
            }
        }
        let reduce = cx.reduce_motion();
        let elapsed = hub.anim_start.elapsed().as_secs_f32();
        let mut body = column().items_center().pt(px(if compact {
            14.
        } else {
            ((f32::from(w.viewport_size().height) - 580.) * 0.36 + 38.).clamp(38., 136.)
        }));
        let art_size = if compact { 72. } else { 96. };
        let heading_el = if recording {
            qoder_shimmer_text("draft-head-listen", "正在聆听…", ui, cx).into_any_element()
        } else if waiting {
            row()
                .gap(ui.s(8.))
                .child(qoder_thinking_matrix(
                    ui.primary(),
                    elapsed,
                    f32::from(ui.s(14.0)),
                    reduce,
                ))
                .child(qoder_shimmer_text(
                    "draft-head-wait",
                    "正在处理听写",
                    ui,
                    cx,
                ))
                .into_any_element()
        } else {
            div().child("OddlyVoice").into_any_element()
        };
        let breath = if recording && !reduce {
            0.5 + 0.5 * (elapsed * 2.4).sin()
        } else {
            0.0
        };
        let card_border = if recording {
            lerp_hsla(ui.role("primary-border"), ui.primary(), breath * 0.45)
        } else if waiting {
            ui.role("primary-border")
        } else {
            ui.border()
        };
        let (logo_src, logo_px) = crate::assets::brand_logo(
            if ui.is_dark() {
                crate::assets::LogoVariant::FullDark
            } else {
                crate::assets::LogoVariant::FullLight
            },
            self.logo_frame,
            f32::from(ui.s(art_size)),
            w,
            cx,
        );
        let logo_radius = px(logo_px * 0.225);
        body = body
            .child(
                div()
                    .size(px(logo_px))
                    .rounded(logo_radius)
                    .shadow(ui.shadows("shadow-forge-card").unwrap())
                    .child(img(logo_src).size(px(logo_px))),
            )
            .child(
                div()
                    .text_size(ui.fs(22.))
                    .line_height(ui.fs(32.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .mt(ui.s(14.))
                    .child(heading_el),
            )
            .child(keys);
        let input = column()
            .w_full()
            .max_w(ui.s(690.))
            .mt(ui.s(if compact { 20. } else { 32. }))
            .p(ui.s(14.))
            .gap(ui.s(10.))
            .rounded(ui.s(20.))
            .bg(ui.surface())
            .shadow(ui.shadows("shadow-border").unwrap())
            .border_1()
            .border_color(card_border)
            .child(
                ui.textarea(&self.draft, "听写草稿")
                    .appearance(false)
                    .bordered(false)
                    .h(ui.s(if compact { 78. } else { 108. })),
            )
            .when(hub.draft_active, |d| {
                d.child(
                    row()
                        .gap(ui.s(10.))
                        .child(if recording {
                            qoder_mic_badge(
                                ui,
                                f32::from(ui.s(24.0)),
                                f32::from(ui.s(13.0)),
                                true,
                                hub.level,
                                elapsed,
                                reduce,
                            )
                            .into_any_element()
                        } else {
                            row()
                                .size(ui.s(24.))
                                .rounded_full()
                                .bg(ui.role("primary-bg"))
                                .justify_center()
                                .child(qoder_thinking_matrix(
                                    ui.primary(),
                                    elapsed,
                                    f32::from(ui.s(12.0)),
                                    reduce,
                                ))
                                .into_any_element()
                        })
                        .child(qoder_live_waveform(
                            ui,
                            hub.level_history.snapshot(),
                            recording,
                            hub.level_history.scroll_fraction(Instant::now()),
                            elapsed,
                            f32::from(ui.s(104.)),
                            f32::from(ui.s(24.)),
                        ))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_color(ui.subtle())
                                .child(if hub.pick.visible {
                                    div().child("在候选面板中选择结果").into_any_element()
                                } else if !hub.hud.text.is_empty() {
                                    div().child(hub.hud.text.clone()).into_any_element()
                                } else if waiting {
                                    qoder_shimmer_text(
                                        "draft-wait-txt",
                                        "正在整理识别结果…",
                                        ui,
                                        cx,
                                    )
                                    .into_any_element()
                                } else {
                                    qoder_shimmer_text("draft-listen-txt", "请直接说话…", ui, cx)
                                        .into_any_element()
                                }),
                        )
                        .child(
                            ui.icon_button("cancel-record", "x", "取消本次听写")
                                .on_click(cx.listener(|v, _, _, cx| v.send(Msg::DraftCancel, cx))),
                        ),
                )
            })
            .child(
                row()
                    .gap(ui.s(6.))
                    .child(self.draft_channel_picker(ui, hub, cx))
                    .child(div().h(ui.s(14.)).w(px(1.)).bg(ui.border()))
                    .child(
                        ui.icon_button("mic-settings", "adjustments", "麦克风与声音")
                            .text_color(ui.subtle())
                            .on_click(cx.listener(|v, _, _, cx| v.go(Audio, cx))),
                    )
                    .child(div().flex_1())
                    .when(chars != 0, |el| {
                        el.child(
                            div()
                                .mr(ui.s(4.))
                                .text_size(ui.fs(12.))
                                .text_color(ui.subtle())
                                .child(format!("{chars} 字")),
                        )
                    })
                    .child(
                        ui.button(
                            "record",
                            if recording {
                                Variant::Danger
                            } else {
                                Variant::Primary
                            },
                            Size::Medium,
                        )
                        .rounded(ui.s(18.))
                        .h(ui.ctrl_h(34., 13.))
                        .px(ui.s(15.))
                        .disabled(waiting || (!hub.draft_active && channel_issue.is_some()))
                        .child(
                            icon(if recording {
                                "player-stop-filled"
                            } else {
                                "microphone"
                            })
                            .size(ui.s(15.)),
                        )
                        .child(if recording {
                            "结束听写"
                        } else if waiting {
                            "等待定稿"
                        } else {
                            "开始听写"
                        })
                        .on_click(cx.listener(|v, _, _, cx| v.send(Msg::DraftToggle, cx))),
                    ),
            );
        body = body.child(input);
        if !hub.draft_active
            && let Some(reason) = channel_issue
        {
            let channel = s.channel.clone();
            body = body.child(
                row()
                    .flex_wrap()
                    .justify_center()
                    .mt(ui.s(8.))
                    .gap(ui.s(6.))
                    .child(div().text_color(ui.role("warning")).child(reason))
                    .child(
                        ui.button("draft-configure-channel", Variant::Outline, Size::Small)
                            .child("管理语音插件")
                            .on_click(cx.listener(move |v, _, w, cx| {
                                if channel == MULTI_CHANNEL {
                                    v.go(InstalledPlugins, cx);
                                } else {
                                    v.open_plugin_config(channel.clone(), w, cx);
                                }
                            })),
                    ),
            );
        }
        if self.confirm == Some(ConfirmAction::NewDraft) {
            return body.child(
                row()
                    .mt(ui.s(18.))
                    .gap(ui.s(10.))
                    .child("清空当前草稿并新建听写？")
                    .child(
                        ui.button("confirm-cancel", Variant::Outline, Size::Medium)
                            .child("取消")
                            .on_click(cx.listener(|v, _, _, cx| {
                                v.confirm = None;
                                cx.notify();
                            })),
                    )
                    .child(
                        ui.button("confirm-new", Variant::Danger, Size::Medium)
                            .child("清空并新建")
                            .on_click(cx.listener(|v, _, w, cx| v.new_draft(w, cx))),
                    ),
            );
        }
        let mut actions = row()
            .mt(ui.s(16.))
            .gap(ui.s(10.))
            .flex_wrap()
            .justify_center();
        for (id, page) in [
            ("quick-history", History),
            ("quick-compare", Compare),
            ("quick-keys", Keys),
        ] {
            let (glyph, name) = page.info();
            actions = actions.child(
                ui.button(id, Variant::Ghost, Size::Medium)
                    .text_color(ui.subtle())
                    .text_size(ui.fs(12.))
                    .child(icon(glyph).size(ui.s(14.)))
                    .child(name)
                    .on_click(cx.listener(move |v, _, _, cx| v.go(page, cx))),
            );
        }
        body.child(actions).child(
            div()
                .mt(ui.s(if compact { 10. } else { 26. }))
                .text_size(ui.fs(11.))
                .text_color(ui.role("text-tertiary"))
                .child(if s.is_multi() {
                    "语音将并行发送至所选插件，定稿后写入草稿"
                } else {
                    "语音将发送至当前语音插件，定稿后写入草稿"
                }),
        )
    }
}
