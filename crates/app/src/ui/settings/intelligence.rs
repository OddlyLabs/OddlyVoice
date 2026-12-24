use super::pages::{note, section, setting, title};
use super::*;
use oddly_core::{jev::JevMode, llm, util::validate_https_or_loopback_url};

pub(super) struct Fields {
    url: Entity<InputState>,
    key: Entity<InputState>,
    model: Entity<InputState>,
    prompt: Entity<TextareaState>,
    jev_key: Entity<InputState>,
    jev_url: Entity<InputState>,
    jev_model: Entity<InputState>,
    preview: bool,
}

impl Fields {
    pub(super) fn new(s: &Settings, w: &mut Window, cx: &mut Context<SettingsView>) -> Self {
        let mut field = |text: &str, placeholder: &'static str, mask| {
            cx.new(|cx| {
                InputState::new(w, cx)
                    .default_value(text.to_owned())
                    .placeholder(placeholder)
                    .masked(mask)
            })
        };
        Self {
            url: field(&s.llm.base_url, "服务地址", false),
            key: field(&s.llm.api_key, "API Key", true),
            model: field(&s.llm.model, "模型名称", false),
            jev_key: field(&s.jev.key, "API Key", true),
            jev_url: field(&s.jev.endpoint, "默认地址", false),
            jev_model: field(&s.jev.model, "默认模型", false),
            prompt: cx.new(|cx| {
                TextareaState::new(w, cx)
                    .default_value(s.llm.system_prompt.clone())
                    .rows(3)
                    .placeholder("留空使用默认定稿提示词")
            }),
            preview: false,
        }
    }

    fn collect(&self, s: &mut Settings, cx: &App) {
        let value = |field: &Entity<InputState>| field.read(cx).value().trim().to_string();
        s.llm.base_url = value(&self.url);
        s.llm.api_key = value(&self.key);
        s.llm.model = value(&self.model);
        s.llm.system_prompt = self.prompt.read(cx).value().to_string();
        s.jev.endpoint = value(&self.jev_url);
        s.jev.model = value(&self.jev_model);
        s.jev.key = value(&self.jev_key);
    }

    #[allow(dead_code)]
    pub(super) fn sync(&self, s: &Settings, w: &mut Window, cx: &mut App) {
        self.url
            .update(cx, |f, cx| f.set_value(s.llm.base_url.clone(), w, cx));
        self.key
            .update(cx, |f, cx| f.set_value(s.llm.api_key.clone(), w, cx));
        self.model
            .update(cx, |f, cx| f.set_value(s.llm.model.clone(), w, cx));
        self.prompt
            .update(cx, |f, cx| f.set_value(s.llm.system_prompt.clone(), w, cx));
        self.jev_key
            .update(cx, |f, cx| f.set_value(s.jev.key.clone(), w, cx));
        self.jev_url
            .update(cx, |f, cx| f.set_value(s.jev.endpoint.clone(), w, cx));
        self.jev_model
            .update(cx, |f, cx| f.set_value(s.jev.model.clone(), w, cx));
    }
}

fn status(ui: QTheme, s: &AsyncStatus, elapsed: f32, cx: &App) -> Div {
    match s {
        AsyncStatus::Idle => div(),
        AsyncStatus::Busy => row()
            .gap(ui.s(8.))
            .px(ui.s(10.))
            .py(ui.s(6.))
            .rounded(ui.s(8.))
            .bg(ui.role("fill-tertiary"))
            .child(motion::qoder_thinking_matrix(
                ui.primary(),
                elapsed,
                f32::from(ui.s(12.0)),
                cx.reduce_motion(),
            ))
            .child(
                div()
                    .text_size(ui.fs(12.))
                    .text_color(ui.subtle())
                    .child(motion::qoder_shimmer_text(
                        "intel-test-busy",
                        "正在测试连接…",
                        ui,
                        cx,
                    )),
            ),
        AsyncStatus::Err(err) => row()
            .gap(ui.s(6.))
            .px(ui.s(10.))
            .py(ui.s(6.))
            .rounded(ui.s(8.))
            .bg(ui.role("error-bg"))
            .text_color(ui.role("error"))
            .text_size(ui.fs(12.5))
            .child(icon("alert-triangle").size(ui.s(14.)))
            .child(err.clone()),
        AsyncStatus::Ok(msg) => row()
            .gap(ui.s(6.))
            .px(ui.s(10.))
            .py(ui.s(6.))
            .rounded(ui.s(8.))
            .bg(ui.role("success-bg"))
            .text_color(ui.role("success"))
            .text_size(ui.fs(12.5))
            .child(icon("circle-check").size(ui.s(14.)))
            .child(msg.clone()),
    }
}

impl SettingsView {
    fn form(&self, cx: &App) -> Settings {
        let mut next = self.hub.read(cx).snapshot_settings.clone();
        self.fields.collect(&mut next, cx);
        next
    }

    pub(super) fn intelligence(&self, ui: QTheme, hub: &AppHub, cx: &Context<Self>) -> Div {
        let s = &hub.snapshot_settings;
        let fields = &self.fields;
        let field = |id: &'static str, state: &Entity<InputState>, label: &'static str| {
            row()
                .gap(ui.s(12.))
                .child(
                    div()
                        .w(ui.s(92.))
                        .text_size(ui.fs(12.5))
                        .text_color(ui.subtle())
                        .child(label),
                )
                .child(div().min_w_0().flex_1().child(ui.input(id, state, label)))
        };
        let mut llm_card = ui
            .card()
            .p(ui.s(16.))
            .gap(ui.s(12.))
            .child(self.switch(
                ui,
                "融合定稿",
                "使用兼容 Chat Completions 的服务合并多路候选。",
                s.llm.enabled,
                |s, on| s.llm.enabled = on,
            ))
            .child(div().h(px(1.)).w_full().bg(ui.role("border-quaternary")))
            .child(field("llm-url", &fields.url, "服务地址"))
            .child(field("llm-key", &fields.key, "API Key"))
            .child(field("llm-model", &fields.model, "模型名称"))
            .child(ui.textarea(&fields.prompt, "系统提示词").h(ui.s(76.)))
            .child(
                row()
                    .gap(ui.s(8.))
                    .child(
                        ui.button("llm-test", Variant::Outline, Size::Medium)
                            .disabled(matches!(hub.llm_test, AsyncStatus::Busy))
                            .child("测试连接")
                            .on_click(cx.listener(|v, _, _, cx| {
                                let cfg = v.form(cx).llm;
                                v.hub.update(cx, |h, cx| h.run_llm_test(cfg, cx));
                            })),
                    )
                    .child(
                        ui.button("preview", Variant::Ghost, Size::Medium)
                            .child(if fields.preview {
                                "关闭预览"
                            } else {
                                "预览提示词"
                            })
                            .on_click(cx.listener(|v, _, _, cx| {
                                v.fields.preview = !v.fields.preview;
                                v.drawer_anim_start = std::time::Instant::now();
                                cx.notify();
                            })),
                    )
                    .child(div().flex_1())
                    .child(
                        ui.primary_button("save-llm", "保存配置")
                            .on_click(cx.listener(|v, _, _, cx| v.save_form(cx))),
                    ),
            )
            .child(status(
                ui,
                &hub.llm_test,
                hub.anim_start.elapsed().as_secs_f32(),
                cx,
            ));
        if fields.preview {
            let drawer_e = self.drawer_ease(cx.reduce_motion());
            let candidates = hub
                .last_multi_candidates
                .read()
                .unwrap_or_else(|e| e.into_inner());
            let preview = llm::preview_prompt(&self.form(cx).llm, Some(&candidates));
            llm_card = llm_card.child(
                column()
                    .gap(ui.s(6.))
                    .p(ui.s(12.))
                    .mt(px((1.0 - drawer_e) * 4.0))
                    .opacity(0.3 + 0.7 * drawer_e)
                    .rounded(ui.s(8.))
                    .bg(ui.role("bg-elevated"))
                    .border_1()
                    .border_color(ui.role("border-quaternary"))
                    .child(note(ui, preview.system))
                    .child(note(ui, preview.user)),
            );
        }
        llm_card = llm_card
            .child(div().h(px(1.)).w_full().bg(ui.role("border-quaternary")))
            .child(self.switch(
                ui,
                "自动写入",
                "定稿完成后直接上屏，无需手动确认。",
                s.llm.auto_insert,
                |s, b| s.llm.auto_insert = b,
            ))
            .child(self.switch(
                ui,
                "跳过相似候选",
                "多路候选高度一致时直接采用，省去 LLM 耗时与 Token。",
                s.llm.skip_similar,
                |s, b| s.llm.skip_similar = b,
            ));

        let mut jev_card = ui.card().p(ui.s(16.)).gap(ui.s(12.)).child(setting(
            ui,
            "选择服务",
            "只挑选已有结果，保留原文不改写。",
            self.choose(
                ui,
                "jev-mode",
                match s.jev.mode {
                    JevMode::Off => "关闭",
                    JevMode::Official => "Jev",
                    JevMode::Yce => "自定义池",
                },
                s.jev.mode,
                vec![
                    (JevMode::Off, "关闭".into()),
                    (JevMode::Official, "Jev".into()),
                ],
                |s, v| s.jev.mode = v,
            ),
        ));
        if s.jev.mode == JevMode::Official {
            jev_card = jev_card
                .child(div().h(px(1.)).w_full().bg(ui.role("border-quaternary")))
                .child(field("jev-key", &fields.jev_key, "API Key"))
                .child(field("jev-url", &fields.jev_url, "服务地址"))
                .child(field("jev-model", &fields.jev_model, "模型名称"))
                .child(
                    row()
                        .gap(ui.s(8.))
                        .child(
                            ui.button("jev-test", Variant::Outline, Size::Medium)
                                .disabled(matches!(hub.jev_test, AsyncStatus::Busy))
                                .child("测试选择")
                                .on_click(cx.listener(|v, _, _, cx| {
                                    let cfg = v.form(cx).jev;
                                    v.hub.update(cx, |h, cx| h.run_jev_test(cfg, cx));
                                })),
                        )
                        .child(div().flex_1())
                        .child(
                            ui.primary_button("save-jev", "保存配置")
                                .on_click(cx.listener(|v, _, _, cx| v.save_form(cx))),
                        ),
                )
                .child(status(
                    ui,
                    &hub.jev_test,
                    hub.anim_start.elapsed().as_secs_f32(),
                    cx,
                ));
        }

        column()
            .pt(ui.s(12.))
            .gap(ui.s(12.))
            .child(title(ui, "多渠道智能定稿"))
            .child(note(
                ui,
                "开启后，多路候选文字会发送到你配置的服务。融合定稿优先于智能选择；密钥经系统加密保护仅保存在本机。",
            ))
            .child(llm_card)
            .child(section(ui, "智能选择"))
            .child(jev_card)
    }

    fn save_form(&mut self, cx: &mut Context<Self>) {
        let next = self.form(cx);
        if !next.llm.base_url.is_empty()
            && let Err(e) = validate_https_or_loopback_url(&next.llm.base_url, "LLM 服务地址")
        {
            self.toast(format!("LLM 服务地址无效：{e:#}"), cx);
            return;
        }
        if !next.jev.endpoint.is_empty()
            && let Err(e) = validate_https_or_loopback_url(&next.jev.endpoint, "Jev 服务地址")
        {
            self.toast(format!("Jev 服务地址无效：{e:#}"), cx);
            return;
        }
        self.update(cx, |s| {
            s.llm = next.llm;
            s.jev = next.jev;
        });
        self.toast("配置已保存", cx);
    }
}
