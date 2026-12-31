use super::pages::{error_banner, note, setting, settings_group, title};
use super::*;
use gpui_kit::{
    Task,
    component::{
        searchable_list::SearchableVec,
        select::{SelectEvent, SelectState},
    },
};
use oddly_core::{
    jev::{JevMode, SelectionThreshold},
    llm,
    util::validate_https_or_loopback_url,
};

type ModelPicker = SearchableVec<String>;

pub(super) struct Fields {
    url: Entity<InputState>,
    key: Entity<InputState>,
    model: Entity<InputState>,
    fallback_model: Entity<InputState>,
    model_picker: Entity<SelectState<ModelPicker>>,
    model_request: Option<Task<()>>,
    model_list: Option<Result<(), String>>,
    prompt: Entity<TextareaState>,
    jev_key: Entity<InputState>,
    jev_url: Entity<InputState>,
    jev_model: Entity<InputState>,
    jev_pool: Entity<TextareaState>,
    preview: bool,
}

impl Fields {
    pub(super) fn new(s: &Settings, w: &mut Window, cx: &mut Context<SettingsView>) -> Self {
        let model_picker = cx
            .new(|cx| SelectState::new(ModelPicker::new(Vec::new()), None, w, cx).searchable(true));
        let mut field = |text: &str, placeholder: &'static str, mask| {
            cx.new(|cx| {
                InputState::new(w, cx)
                    .default_value(text.to_owned())
                    .placeholder(placeholder)
                    .masked(mask)
            })
        };
        let fields = Self {
            url: field(&s.llm.base_url, "服务地址", false),
            key: field(&s.llm.api_key, "API Key", true),
            model: field(&s.llm.model, "模型名称", false),
            fallback_model: field(
                &s.llm.fallback_model,
                "可选，主模型不存在时使用同一服务的备用模型",
                false,
            ),
            model_picker,
            model_request: None,
            model_list: None,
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
        };
        for input in [&fields.url, &fields.key] {
            cx.subscribe(input, |view, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    view.fields.model_request = None;
                    view.fields.model_list = None;
                    cx.notify();
                }
            })
            .detach();
        }
        cx.subscribe_in(
            &fields.model_picker,
            w,
            |view, _, event: &SelectEvent<ModelPicker>, w, cx| {
                if let SelectEvent::Confirm(Some(model)) = event
                    && matches!(view.fields.model_list, Some(Ok(())))
                {
                    view.fields
                        .model
                        .update(cx, |f, cx| f.set_value(model.clone(), w, cx));
                }
            },
        )
        .detach();
        fields
    }

    fn collect(&self, s: &mut Settings, cx: &App) {
        let value = |field: &Entity<InputState>| field.read(cx).value().trim().to_string();
        s.llm.base_url = value(&self.url);
        s.llm.api_key = value(&self.key);
        s.llm.model = value(&self.model);
        s.llm.fallback_model = value(&self.fallback_model);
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
        self.fallback_model
            .update(cx, |f, cx| f.set_value(s.llm.fallback_model.clone(), w, cx));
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
            .child(div().text_size(ui.fs(12.)).text_color(ui.subtle()).child(
                motion::qoder_shimmer_text("intel-test-busy", "正在测试连接…", ui, cx),
            )),
        AsyncStatus::Err(err) => error_banner(ui, err.clone()),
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

    fn fetch_llm_models(&mut self, w: &Window, cx: &mut Context<Self>) {
        if self.fields.model_request.is_some() {
            return;
        }
        let cfg = self.form(cx).llm;
        self.fields.model_list = None;
        self.fields.model_request = Some(cx.spawn_in(w, async move |view, cx| {
            let request = tokio::spawn(async move { llm::list_models(&cfg).await });
            let result = match request.await {
                Ok(result) => result.map_err(|e| e.to_string()),
                Err(_) => Err("获取模型失败，请重试".to_owned()),
            };
            let _ = cx.update(|w, cx| {
                view.update(cx, |view, cx| {
                    let fields = &mut view.fields;
                    fields.model_request = None;
                    fields.model_list = Some(result.map(|models| {
                        let current = fields.model.read(cx).value().trim().to_owned();
                        fields.model_picker.update(cx, |picker, cx| {
                            picker.set_items(ModelPicker::new(models), w, cx);
                            picker.set_selected_value(&current, w, cx);
                        });
                    }));
                    cx.notify();
                })
            });
        }));
        cx.notify();
    }

    fn llm_model_field(&self, ui: QTheme, cx: &Context<Self>) -> Div {
        let fields = &self.fields;
        let busy = fields.model_request.is_some();
        column()
            .gap(ui.s(8.))
            .child(
                row()
                    .gap(ui.s(12.))
                    .child(
                        div()
                            .w(ui.s(92.))
                            .text_size(ui.fs(12.5))
                            .text_color(ui.subtle())
                            .child("模型名称"),
                    )
                    .child(div().min_w_0().flex_1().child(ui.input(
                        "llm-model",
                        &fields.model,
                        "模型名称",
                    )))
                    .child(
                        ui.button("llm-fetch-models", Variant::Outline, Size::Medium)
                            .disabled(busy)
                            .child(if busy { "获取中…" } else { "获取模型" })
                            .on_click(cx.listener(|view, _, w, cx| view.fetch_llm_models(w, cx))),
                    ),
            )
            .children(fields.model_list.as_ref().map(|result| {
                match result {
                    Ok(()) => div().w_full().child(
                        ui.select("llm-model-picker", &fields.model_picker, "选择模型")
                            .placeholder("选择模型")
                            .search_placeholder("搜索模型"),
                    ),
                    Err(err) => {
                        let banner = error_banner(ui, err.clone()).id("llm-model-list-error");
                        #[cfg(feature = "screenshots")]
                        let banner = banner.test_support();
                        div().child(banner)
                    }
                }
            }))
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
        // Legacy settings may enable both. Show the strategy the controller actually uses.
        let fusion = s.llm.is_configured() || (s.llm.enabled && s.jev.mode == JevMode::Off);
        let strategy = (!fusion).then_some(s.jev.mode);
        let choices = vec![
            (Some(JevMode::Off), "手动选择".to_owned()),
            (Some(JevMode::Local), "本地定稿（离线）".into()),
            (Some(JevMode::Edit), "二次编辑优选".into()),
            (None, "LLM 融合定稿".into()),
            (
                Some(JevMode::Official),
                "System One（Jev / 本机引擎）".into(),
            ),
            (Some(JevMode::Yce), "多节点池（YCE）".into()),
        ];
        let label = choices
            .iter()
            .find(|(mode, _)| *mode == strategy)
            .unwrap()
            .1
            .clone();
        let hint = if s.auto_insert() {
            "有把握时直接填入输入框，分歧较大时请你确认。"
        } else if !s.jev.is_active() && !s.llm.is_configured() {
            "开启后使用本地定稿，无需配置模型。"
        } else {
            "只推荐结果，按回车或点击候选后才填入。"
        };
        let page = column()
            .pt(ui.s(12.))
            .gap(ui.s(12.))
            .child(title(ui, "多渠道智能定稿"))
            .child(settings_group(
                ui,
                [
                    self.switch(
                        ui,
                        "自动上屏",
                        hint,
                        s.auto_insert(),
                        Settings::set_auto_insert,
                    ),
                    setting(
                        ui,
                        "定稿方式",
                        match strategy {
                            None if !s.llm.is_configured() => {
                                "填好服务地址、API Key 和模型并保存后生效。当前需手选。"
                            }
                            None => "将候选文本交给所配置的模型合并。",
                            Some(JevMode::Local) => {
                                "在本机比较多路结果，识别渠道仍按各自配置运行。"
                            }
                            Some(JevMode::Off) => "每次从原始候选中选择。",
                            Some(JevMode::Edit) => {
                                "等全部渠道完成后优选原句。未选插件时可手动复制候选。"
                            }
                            _ => "由决策模型选择一条原文。请先配置并测试服务。",
                        },
                        self.choose(ui, "jev-mode", label, strategy, choices, |s, mode| {
                            s.llm.enabled = mode.is_none();
                            s.jev.mode = mode.unwrap_or(JevMode::Off);
                            if mode == Some(JevMode::Off) {
                                s.llm.auto_insert = false;
                            }
                        }),
                    ),
                ],
            ));
        if fusion {
            let wait = if s.llm.wait_for_all {
                None
            } else {
                Some(s.llm.wait_sources)
            };
            let mut wait_choices = vec![(Some(0usize), "自动（过半）".to_owned())];
            wait_choices.extend((2..=10).map(|n| (Some(n), format!("{n} 个来源"))));
            wait_choices.push((None, "全部来源".to_owned()));
            let wait_label = wait_choices
                .iter()
                .find(|(value, _)| *value == wait)
                .map_or_else(|| "自动（过半）".to_owned(), |(_, label)| label.clone());
            let mut llm_form = column()
                .py(ui.s(14.))
                .gap(ui.s(12.))
                .child(field("llm-url", &fields.url, "服务地址"))
                .child(field("llm-key", &fields.key, "API Key"))
                .child(self.llm_model_field(ui, cx))
                .child(field(
                    "llm-fallback-model",
                    &fields.fallback_model,
                    "备用模型",
                ))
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
                llm_form = llm_form.child(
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
            return page.child(settings_group(
                ui,
                [
                    llm_form,
                    setting(
                        ui,
                        "等待来源数",
                        match wait {
                            None => "等所有来源结束后再定稿。",
                            Some(0) => {
                                "过半来源返回有效结果后最多再等 120 毫秒，也可指定数量立即定稿。"
                            }
                            Some(_) => {
                                "收到指定数量的有效结果就立即定稿。全部结束仍不足时，使用已有结果。"
                            }
                        },
                        self.choose(
                            ui,
                            "llm-wait-sources",
                            wait_label,
                            wait,
                            wait_choices,
                            |s, value| {
                                s.llm.wait_for_all = value.is_none();
                                s.llm.wait_sources = value.unwrap_or_default();
                            },
                        ),
                    ),
                    self.switch(
                        ui,
                        "自动重试",
                        "连接中断或服务暂时不可用时，在原超时内重试一次。已收到文字时可手动重试。",
                        s.llm.auto_retry,
                        |s, b| s.llm.auto_retry = b,
                    ),
                    self.switch(
                        ui,
                        "跳过相似候选",
                        "多路候选高度一致时直接采用，省去 LLM 耗时与 Token。",
                        s.llm.skip_similar,
                        |s, b| s.llm.skip_similar = b,
                    ),
                ],
            ));
        }
        if s.jev.mode == JevMode::Off {
            return page;
        }
        let mut items = Vec::new();
        let form = || column().py(ui.s(14.)).gap(ui.s(12.));
        if s.jev.mode == JevMode::Local {
            items.push(form().child(note(
                ui,
                "过半渠道一致时可提前定稿。等待结束后，至少三路结果才尝试合并。数字、否定词等关键内容有分歧时请你确认。",
            )));
        } else if s.jev.mode == JevMode::Official {
            items.push(form()
                .child(field("jev-url", &fields.jev_url, "服务地址"))
                .child(field("jev-key", &fields.jev_key, "API Key"))
                .child(field("jev-model", &fields.jev_model, "模型名称"))
                .child(note(
                    ui,
                    "自动识别 /v1/systemone 与 /v1/decisions；指向本机开源服务（如 http://127.0.0.1:11434 或 http://127.0.0.1:3000）时无需填写 API Key。",
                )));
        } else if s.jev.mode == JevMode::Yce {
            items.push(form()
                .child(ui.textarea(&fields.jev_pool, "多节点配置池").h(ui.s(80.)))
                .child(field("jev-model", &fields.jev_model, "默认模型"))
                .child(note(
                    ui,
                    "每行按「别名|密钥|地址」填写，失败节点自动冷却 60 秒并故障转移；本机地址密钥可留空。",
                )));
        }

        if s.jev.mode == JevMode::Edit {
            let editors: Vec<_> = hub
                .plugins
                .iter()
                .filter_map(|p| {
                    let id = p.manifest.editor_id()?;
                    Some((id, p.manifest.display_short().to_string()))
                })
                .collect();
            let [first, second] = &s.jev.editors;
            let menu = |slot: usize, empty: &str| {
                let mut options = vec![(String::new(), empty.to_string())];
                options.extend(
                    editors
                        .iter()
                        .filter(|(id, _)| slot == 0 || id != first)
                        .cloned(),
                );
                let label = options
                    .iter()
                    .find(|(id, _)| id == &s.jev.editors[slot])
                    .map(|(_, name)| name.clone())
                    .unwrap_or_else(|| "请重新选择".into());
                (label, options)
            };
            let (label, options) = menu(0, "手动复制");
            items.push(setting(
                ui,
                "优选插件",
                "仅列出支持文字优选的插件。",
                self.choose(
                    ui,
                    "editor-primary",
                    label,
                    first.clone(),
                    options,
                    |s, id| {
                        if id.is_empty() || id == s.jev.editors[1] {
                            s.jev.editors[1].clear();
                        }
                        s.jev.editors[0] = id;
                    },
                ),
            ));
            if first.is_empty() {
                items.push(form().child(note(ui, "录音结束后，点候选窗的「复制候选」，将原句和优选指令粘贴到支持文字编辑的输入法。应用不会自动发送或读取剪贴板。")));
            } else {
                let (label, options) = menu(1, "不启用");
                items.push(setting(
                    ui,
                    "第二个插件",
                    "两路选择一致才会采纳。分歧或失败时，按本地推荐手选。",
                    self.choose(
                        ui,
                        "editor-second",
                        label,
                        second.clone(),
                        options,
                        |s, id| s.jev.editors[1] = id,
                    ),
                ));
                let mut info = form().child(note(
                    ui,
                    "所选服务会收到所有渠道的有效原文，不含录音。原文完全相同时直接采纳。",
                ));
                for id in &s.jev.editors {
                    if let Some((_, url)) = id.split_once('|') {
                        info = info.child(note(ui, format!("接收地址  {url}")));
                    }
                }
                if let Err(e) = s.text_editors(&hub.plugins) {
                    info = info.child(error_banner(ui, e.to_string()));
                }
                items.push(info);
            }
        } else if s.jev.mode != JevMode::Off {
            let wait_bucket: u64 = match s.jev.selection_wait_ms {
                0..=750 => 500,
                751..=1500 => 1000,
                1501..=2250 => 2000,
                2251..=3250 => 2500,
                _ => 4000,
            };
            let conf_tier = confidence_tier(s.jev.min_confidence);

            if s.jev.mode != JevMode::Local {
                items.push(self.switch(
                    ui,
                    "高一致直出",
                    "多路完全一致或高共识时 0ms 直接采纳，跳过模型耗时与费用。",
                    s.jev.skip_similar,
                    |s, b| s.jev.skip_similar = b,
                ));
                items.push(setting(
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
                ));
            }
            items.push(setting(
                ui,
                "慢渠道等待上限",
                "从首条结果开始计时。超时先展示候选，手选前仍可根据迟到的结果定稿。",
                self.choose(
                    ui,
                    "jev-wait-ms",
                    match wait_bucket {
                        500 => "0.5 秒",
                        1000 => "1.0 秒（推荐）",
                        2000 => "2.0 秒",
                        2500 => "2.5 秒",
                        _ => "4.0 秒",
                    },
                    wait_bucket,
                    vec![
                        (500u64, "0.5 秒".into()),
                        (1000u64, "1.0 秒（推荐）".into()),
                        (2000u64, "2.0 秒".into()),
                        (2500u64, "2.5 秒".into()),
                        (4000u64, "4.0 秒".into()),
                    ],
                    |s, v| s.jev.selection_wait_ms = v,
                ),
            ));

            if s.jev.mode != JevMode::Local {
                items.push(setting(
                    ui,
                    "低置信转手选",
                    "决策模型把握不足或主动弃权时暂停自动上屏，高亮推荐项待回车确认。",
                    self.choose(
                        ui,
                        "jev-min-conf",
                        match conf_tier {
                            0 => "关闭（不设置信度门槛）",
                            45 => "宽松（< 45% 转手选）",
                            55 => "标准（< 55% 转手选）",
                            _ => "严格（< 70% 转手选）",
                        },
                        conf_tier,
                        vec![
                            (0u8, "关闭（不设置信度门槛）".into()),
                            (45u8, "宽松（< 45% 转手选）".into()),
                            (55u8, "标准（< 55% 转手选）".into()),
                            (70u8, "严格（< 70% 转手选）".into()),
                        ],
                        |s, v| s.jev.min_confidence = (v as f64) / 100.0,
                    ),
                ));
            }
        }
        if matches!(s.jev.mode, JevMode::Official | JevMode::Yce)
            || (s.jev.mode == JevMode::Edit && s.jev.is_active())
        {
            let actions = row().gap(ui.s(8.)).child(
                ui.button("jev-test", Variant::Outline, Size::Medium)
                    .disabled(matches!(hub.jev_test, AsyncStatus::Busy))
                    .child("测试优选")
                    .on_click(cx.listener(|v, _, _, cx| {
                        let cfg = v.form(cx).jev;
                        v.hub.update(cx, |h, cx| h.run_jev_test(cfg, cx));
                    })),
            );
            items.push(
                form()
                    .child(
                        actions.child(div().flex_1()).child(
                            ui.primary_button("save-jev", "保存配置")
                                .on_click(cx.listener(|v, _, _, cx| v.save_form(cx))),
                        ),
                    )
                    .child(status(
                        ui,
                        &hub.jev_test,
                        hub.anim_start.elapsed().as_secs_f32(),
                        cx,
                    )),
            );
        }

        page.child(settings_group(ui, items))
    }

    fn save_form(&mut self, cx: &mut Context<Self>) {
        let next = self.form(cx);
        if next.llm.enabled
            && !next.llm.base_url.is_empty()
            && let Err(e) = validate_https_or_loopback_url(&next.llm.base_url, "LLM 服务地址")
        {
            self.toast(format!("LLM 服务地址无效：{e:#}"), cx);
            return;
        }
        if next.jev.mode == JevMode::Official
            && !next.jev.endpoint.is_empty()
            && let Err(e) = validate_https_or_loopback_url(&next.jev.endpoint, "智能选择服务地址")
        {
            self.toast(format!("智能选择服务地址无效：{e:#}"), cx);
            return;
        }
        self.update(cx, |s| {
            if next.llm.enabled {
                s.llm = next.llm;
            } else {
                s.jev = next.jev;
            }
        });
        self.toast("配置已应用，正在保存", cx);
    }
}
