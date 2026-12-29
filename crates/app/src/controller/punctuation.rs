use oddly_core::util::strip_punctuation;
use oddly_platform::{CaretContext, CaretContextProbe};
use std::borrow::Cow;

#[derive(Default)]
pub(super) struct StreamingPunctuation {
    probe: Option<CaretContextProbe>,
    inline: bool,
}

impl StreamingPunctuation {
    pub fn new(probe: Option<CaretContextProbe>) -> Self {
        Self {
            probe,
            inline: false,
        }
    }

    pub fn apply<'a>(&mut self, text: &'a str, strip: bool) -> Cow<'a, str> {
        if !text.is_empty()
            && let Some(probe) = self.probe.take()
        {
            // Classify once before the first edit, never against our own streamed text.
            self.inline = probe
                .try_read()
                .is_some_and(|context| suppresses_sentence_end(&context.before, &context.after));
        }
        if strip {
            Cow::Owned(strip_punctuation(text))
        } else if self.inline
            && let Some(adjusted) = trim_sentence_end(text)
        {
            Cow::Owned(adjusted)
        } else {
            Cow::Borrowed(text)
        }
    }
}

fn line_break(c: char) -> bool {
    matches!(c, '\r' | '\n' | '\u{2028}' | '\u{2029}')
}

fn closing_mark(c: char) -> bool {
    ")]）】》」』”’".contains(c)
}

fn suppresses_sentence_end(before: &str, after: &str) -> bool {
    let Some(next) = after.chars().find(|&c| line_break(c) || !c.is_whitespace()) else {
        return false;
    };
    if sentence_mark(next) || closing_mark(next) || ",;:，、；：".contains(next) {
        return true;
    }
    // A previous sentence can end on the same line, including inside quotes.
    let previous = before
        .trim_end_matches(|c: char| c.is_whitespace() && !line_break(c))
        .trim_end_matches(|c| closing_mark(c) || matches!(c, '"' | '\''));
    let after_decimal_point = next.is_ascii_digit()
        && after.starts_with(next)
        && before
            .strip_suffix('.')
            .is_some_and(|s| s.ends_with(|c: char| c.is_ascii_digit()));
    next.is_alphanumeric() && (!previous.ends_with(sentence_mark) || after_decimal_point)
}

fn sentence_mark(c: char) -> bool {
    matches!(c, '。' | '！' | '？' | '．' | '…' | '.' | '!' | '?')
}

pub(super) fn trim_sentence_end(text: &str) -> Option<String> {
    let end = text.trim_end();
    let stem = end.trim_end_matches(sentence_mark);
    if stem == end || stem.trim().is_empty() {
        return None;
    }
    // Keep URL punctuation and final periods that are part of an abbreviation such as U.S.
    let marks = &end[stem.len()..];
    let token = stem.split_whitespace().next_back().unwrap_or_default();
    let keep = if token.contains("://") || token.starts_with("www.") {
        marks.bytes().take_while(u8::is_ascii).count()
    } else if marks.starts_with('.')
        && token.contains('.')
        && token
            .split('.')
            .all(|part| part.len() == 1 && part.as_bytes()[0].is_ascii_alphabetic())
    {
        1
    } else {
        0
    };
    if keep == marks.len() {
        return None;
    }
    let prefix = &end[..stem.len() + keep];
    Some([prefix, &text[end.len()..]].concat())
}

pub(super) fn adapt_to_context(adjusted: String, context: &CaretContext) -> Option<String> {
    suppresses_sentence_end(&context.before, &context.after).then_some(adjusted)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn adjusted(text: &str, before: &str, after: &str) -> Option<String> {
        adapt_to_context(
            trim_sentence_end(text)?,
            &CaretContext {
                before: before.into(),
                after: after.into(),
            },
        )
    }

    #[test]
    fn drops_only_final_marks_next_to_existing_words_or_punctuation() {
        for suffix in [
            "明天一起开会。",
            "  明天",
            "。我知道了",
            "，之后再走",
            "）",
            " at noon.",
        ] {
            assert_eq!(
                adjusted("好的，没问题？！  ", "我想说", suffix).as_deref(),
                Some("好的，没问题  ")
            );
        }
        assert_eq!(
            adjusted("预算 1,234.56 元。下一项 14:30。", "计划", "到场").as_deref(),
            Some("预算 1,234.56 元。下一项 14:30")
        );
        assert_eq!(
            adjusted("we agreed.", "They said ", " later").as_deref(),
            Some("we agreed")
        );
    }

    #[test]
    fn preserves_at_end_or_when_the_mark_is_part_of_the_text() {
        for suffix in ["", "  ", "\r\n换行", " \n下一段", "\u{2028}新一行"] {
            assert_eq!(adjusted("好吗？", "明天", suffix), None);
        }
        for text in [
            "去看 https://example.com/?",
            "U.S.",
            "他说：‘好。’",
            "14:30",
            "没有标点",
            "？！",
        ] {
            assert_eq!(adjusted(text, "请", "马上出发"), None);
        }
        assert_eq!(
            trim_sentence_end("网址 https://example.com/?。").as_deref(),
            Some("网址 https://example.com/?")
        );
        assert_eq!(trim_sentence_end("U.S.！").as_deref(), Some("U.S."));
    }

    #[test]
    fn recognizes_a_sentence_boundary_in_the_middle_of_a_line() {
        for before in [
            "上一句。",
            "问完了？ ",
            "他说：‘好。’",
            "The first sentence. ",
        ] {
            assert_eq!(adjusted("好吗？", before, "下一句。"), None);
        }
        assert!(suppresses_sentence_end("版本 3.", "14 发布"));
        assert!(suppresses_sentence_end("上句。\n", "这行已有文字"));
        assert!(suppresses_sentence_end("上句。", "。"));
    }

    #[test]
    fn streaming_keeps_the_insertion_decision_as_partials_are_revised() {
        let mut formatting = StreamingPunctuation {
            inline: true,
            ..Default::default()
        };
        assert_eq!(formatting.apply("第一句。", false), "第一句");
        assert_eq!(
            formatting.apply("第一句。第二句！", false),
            "第一句。第二句"
        );
        assert_eq!(formatting.apply("第一句。第二句！", true), "第一句第二句");
        assert_eq!(
            StreamingPunctuation::default().apply("好吗？", false),
            "好吗？"
        );
    }
}
