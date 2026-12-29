use super::{note, title};
use crate::ui::settings::*;
use crate::vocabulary::{MAX_TERM_CHARS, MAX_TERMS, clean_term};

impl SettingsView {
    pub(in crate::ui::settings) fn add_vocabulary_term(
        &mut self,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let input = self.vocabulary_input.read(cx).value();
        let Some(text) = clean_term(&input) else {
            self.toast(
                format!("请输入最多 {MAX_TERM_CHARS} 个字符的词或短语，避免填入敏感信息。"),
                cx,
            );
            return;
        };
        let mut added = false;
        self.hub.update(cx, |h, cx| {
            h.update_settings(cx, |s| added = s.vocabulary.add(text))
        });
        if added {
            self.vocabulary_input
                .update(cx, |field, cx| field.set_value(String::new(), w, cx));
            self.confirm = None;
        } else {
            self.toast("个人词库已满，请先删除一条词条。", cx);
        }
        cx.notify();
    }

    pub(in crate::ui::settings) fn vocabulary(
        &self,
        ui: QTheme,
        hub: &AppHub,
        cx: &Context<Self>,
    ) -> Div {
        let v = &hub.snapshot_settings.vocabulary;
        let clear_confirm = self.confirm == Some(ConfirmAction::ClearVocabulary);
        let mut body = column()
            .pt(ui.s(14.))
            .gap(ui.s(12.))
            .child(title(ui, "个人词库"))
            .child(note(ui, "用来记住人名、术语和项目名。词条保存在这台设备上，退出后仍保留。它们可以帮助推荐候选，软件不会按词库自动替换听写文字。"))
            .child(self.switch(
                ui, "从手动确认的候选学词",
                "多渠道结果有差异时，尝试从你明确选中的版本中提取短词。同一个词在两次听写中得到确认后生效。关闭后保留已有词条。",
                v.learn_from_choices, |s, on| s.vocabulary.learn_from_choices = on,
            ))
            .child(self.switch(
                ui, "将词条发给 Groq Whisper",
                "仅在使用 Groq Whisper 插件连接 Groq 官方服务听写时，将少量已生效的词条随录音发送。请勿添加敏感信息。",
                v.send_to_groq, |s, on| s.vocabulary.send_to_groq = on,
            ))
            .child(row().gap(ui.s(8.)).child(div().min_w_0().flex_1().child(ui.input(
                "vocabulary-input", &self.vocabulary_input, "输入人名或术语",
            ))).child(
                ui.button("vocabulary-add", Variant::Secondary, Size::Medium)
                    .disabled(self.vocabulary_input.read(cx).value().trim().is_empty())
                    .child("添加词条")
                    .on_click(cx.listener(|v, _, w, cx| v.add_vocabulary_term(w, cx))),
            ))
            .child(row().gap(ui.s(8.)).child(note(ui, format!("{} / {MAX_TERMS} 条", v.terms.len())))
                .child(div().flex_1()).child(
                    ui.button("vocabulary-clear", Variant::Outline, Size::Medium)
                        .disabled(v.terms.is_empty())
                        .child(if clear_confirm { "确认清空词库" } else { "清空词库" })
                        .on_click(cx.listener(|view, _, _, cx| {
                            if view.confirm == Some(ConfirmAction::ClearVocabulary) {
                                view.hub.update(cx, |h, cx| h.update_settings(cx, |s| s.vocabulary.terms.clear()));
                                view.confirm = None;
                            } else {
                                view.confirm = Some(ConfirmAction::ClearVocabulary);
                            }
                            cx.notify();
                        })),
                ));
        if v.terms.is_empty() {
            body = body.child(ui.empty(
                "file-text",
                "暂无词条",
                "可以先加一个平时经常被听错的人名或项目名。",
            ));
        }
        for (i, term) in v.terms.iter().enumerate() {
            let text = term.text.clone();
            let (status, tone) = if term.manual {
                ("手动添加", Tone::Neutral)
            } else if term.active() {
                ("已学会", Tone::Neutral)
            } else {
                ("待确认 1 / 2", Tone::Neutral)
            };
            body = body.child(
                row()
                    .gap(ui.s(8.))
                    .py(ui.s(6.))
                    .border_b_1()
                    .border_color(ui.border())
                    .child(div().min_w_0().flex_1().child(term.text.clone()))
                    .child(ui.badge(status, tone))
                    .child(
                        ui.icon_button(("remove-vocabulary", i), "trash", "删除词条")
                            .on_click(cx.listener(move |view, _, _, cx| {
                                view.confirm = None;
                                view.hub.update(cx, |h, cx| {
                                    h.update_settings(cx, |s| {
                                        s.vocabulary
                                            .terms
                                            .retain(|t| !t.text.eq_ignore_ascii_case(&text));
                                    })
                                });
                            })),
                    ),
            );
        }
        body
    }
}
