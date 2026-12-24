use super::pages::{note, section, setting, title};
use super::*;
use oddly_core::{
    jev::{JevMode, SelectionThreshold},
    llm,
    util::validate_https_or_loopback_url,
};

pub(super) struct Fields {
    url: Entity<InputState>,
    key: Entity<InputState>,
    model: Entity<InputState>,
    prompt: Entity<TextareaState>,
    jev_key: Entity<InputState>,
    jev_url: Entity<InputState>,
    jev_model: Entity<InputState>,
    jev_pool: Entity<TextareaState>,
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
            jev_key: field(&s.jev.key, "云端 API Key（本机开源引擎可留空）", true),
            jev_url: field(
                &s.jev.endpoint,
                "https://api.typesafe.ai 或 http://127.0.0.1:11434",
                false,
            ),
            jev_model: field(&s.jev.model, "留空默认 jev-latest（或本机模型名）", false),
            jev_pool: cx.new(|cx| {
                TextareaState::new(w, cx)
                    .default_value(s.jev.pool.clone())
                    .rows(3)
                    .placeholder("每行一条：alias|key|endpoint（本机回环地址 key 可留空）")
            }),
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
        s.jev.pool = self.jev_pool.read(cx).value().to_string();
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
        self.jev_pool
            .update(cx, |f, cx| f.set_value(s.jev.pool.clone(), w, cx));
    }
}

fn confidence_tier(min_confidence: f64) -> u8 {
    if min_confidence <= 0.01 {
        0
    } else if min_confidence < 0.50 {
        45
    } else if min_confidence < 0.63 {
        55
    } else {
        70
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
            "自动优选模式",
            "只挑选已有渠道原文不改写；兼容本地共识、TypeSafe Jev 及 Ollaya / Ollama / laya.cpp / sys1 等开源 System One 引擎。",
            self.choose(
                ui,
                "jev-mode",
                match s.jev.mode {
                    JevMode::Off => "关闭",
                    JevMode::Local => "本地共识（离线）",
                    JevMode::Official => "System One（Jev / 本机引擎）",
                    JevMode::Yce => "多节点池（YCE）",
                },
                s.jev.mode,
                vec![
                    (JevMode::Off, "关闭".into()),
                    (JevMode::Local, "本地共识（离线）".into()),
                    (JevMode::Official, "System One（Jev / 本机引擎）".into()),
                    (JevMode::Yce, "多节点池（YCE）".into()),
                ],
                |s, v| s.jev.mode = v,
            ),
        ));
        if s.jev.mode == JevMode::Local {
            jev_card = jev_card
                .child(div().h(px(1.)).w_full().bg(ui.role("border-quaternary")))
                .child(note(
                    ui,
                    "完全离线零延迟：多路一致或高共识时 0ms 自动上屏（含防复读与防截断保护）；出现实质分歧时自动展开面板并高亮推荐项。",
                ));
        } else if s.jev.mode == JevMode::Official {
            jev_card = jev_card
                .child(div().h(px(1.)).w_full().bg(ui.role("border-quaternary")))
                .child(field("jev-url", &fields.jev_url, "服务地址"))
                .child(field("jev-key", &fields.jev_key, "API Key"))
                .child(field("jev-model", &fields.jev_model, "模型名称"))
                .child(note(
                    ui,
                    "自动识别 /v1/systemone 与 /v1/decisions；指向本机开源服务（如 http://127.0.0.1:11434 或 http://127.0.0.1:3000）时无需填写 API Key。",
                ));
        } else if s.jev.mode == JevMode::Yce {
            jev_card = jev_card
                .child(div().h(px(1.)).w_full().bg(ui.role("border-quaternary")))
                .child(ui.textarea(&fields.jev_pool, "多节点配置池").h(ui.s(80.)))
                .child(field("jev-model", &fields.jev_model, "默认模型"))
                .child(note(
                    ui,
                    "每行按「别名|密钥|地址」填写，失败节点自动冷却 60 秒并故障转移；本机地址密钥可留空。",
                ));
        }

        if s.jev.mode != JevMode::Off {
            let wait_bucket: u64 = match s.jev.selection_wait_ms {
                0..=1500 => 1000,
                1501..=2250 => 2000,
                2251..=3250 => 2500,
                _ => 4000,
            };
            let conf_tier = confidence_tier(s.jev.min_confidence);

            jev_card = jev_card
                .child(div().h(px(1.)).w_full().bg(ui.role("border-quaternary")))
                .child(self.switch(
                    ui,
                    "高一致直出",
                    "多路完全一致或高共识时 0ms 直接采纳，跳过模型耗时与费用。",
                    s.jev.skip_similar,
                    |s, b| s.jev.skip_similar = b,
                ))
                .child(setting(
                    ui,
                    "触发阈值",
                    "达到该比例的渠道定稿后立即进入优选，不必死等最慢渠道。",
                    self.choose(
                        ui,
                        "jev-threshold",
                        match s.jev.selection_threshold {
                            SelectionThreshold::Half => "半数渠道",
                            SelectionThreshold::TwoThirds => "三分之二（推荐）",
                            SelectionThreshold::All => "全部渠道",
                        },
                        s.jev.selection_threshold,
                        vec![
                            (SelectionThreshold::Half, "半数渠道".into()),
                            (SelectionThreshold::TwoThirds, "三分之二（推荐）".into()),
                            (SelectionThreshold::All, "全部渠道".into()),
                        ],
                        |s, v| s.jev.selection_threshold = v,
                    ),
                ))
                .child(setting(
                    ui,
                    "慢渠道等待上限",
                    "首条定稿后最多等待其余渠道多久，超时即用已就绪候选优选。",
                    self.choose(
                        ui,
                        "jev-wait-ms",
                        match wait_bucket {
                            1000 => "1.0 秒",
                            2000 => "2.0 秒",
                            2500 => "2.5 秒（推荐）",
                            _ => "4.0 秒",
                        },
                        wait_bucket,
                        vec![
                            (1000u64, "1.0 秒".into()),
                            (2000u64, "2.0 秒".into()),
                            (2500u64, "2.5 秒（推荐）".into()),
                            (4000u64, "4.0 秒".into()),
                        ],
                        |s, v| s.jev.selection_wait_ms = v,
                    ),
                ));

            if s.jev.mode != JevMode::Local {
                jev_card = jev_card.child(setting(
                    ui,
                    "低置信转手选",
                    "决策模型把握不足或主动弃权时暂停自动上屏，高亮推荐项待回车确认。",
                    self.choose(
                        ui,
                        "jev-min-conf",
                        match conf_tier {
                            0 => "关闭（始终自动上屏）",
                            45 => "宽松（< 45% 转手选）",
                            55 => "标准（< 55% 转手选）",
                            _ => "严格（< 70% 转手选）",
                        },
                        conf_tier,
                        vec![
                            (0u8, "关闭（始终自动上屏）".into()),
                            (45u8, "宽松（< 45% 转手选）".into()),
                            (55u8, "标准（< 55% 转手选）".into()),
                            (70u8, "严格（< 70% 转手选）".into()),
                        ],
                        |s, v| s.jev.min_confidence = (v as f64) / 100.0,
                    ),
                ));
            }

            jev_card = jev_card
                .child(
                    row()
                        .gap(ui.s(8.))
                        .child(
                            ui.button("jev-test", Variant::Outline, Size::Medium)
                                .disabled(matches!(hub.jev_test, AsyncStatus::Busy))
                                .child("测试优选")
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
                "开启后，多路候选将先经本地防复读/防截断与共识评估，有分歧时再交由配置服务裁决。融合定稿优先于智能选择；密钥经系统加密仅保存在本机。",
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
            && let Err(e) = validate_https_or_loopback_url(&next.jev.endpoint, "智能选择服务地址")
        {
            self.toast(format!("智能选择服务地址无效：{e:#}"), cx);
            return;
        }
        self.update(cx, |s| {
            s.llm = next.llm;
            s.jev = next.jev;
        });
        self.toast("配置已保存", cx);
    }
}
