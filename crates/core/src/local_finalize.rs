//! Conservative local fusion of finalized transcripts from distinct recognition channels.

use std::ops::Range;

const MAX_CHANNELS: usize = 10;
const MAX_TOKENS: usize = 512;
const MAX_BYTES: usize = 8192;
const MAX_SPAN_TOKENS: usize = 12;

#[derive(Debug, PartialEq, Eq)]
pub enum Finalization {
    Original(usize),
    Fused { text: String, changed_spans: usize },
}

#[derive(Debug, PartialEq, Eq)]
struct Transcript<'a> {
    text: &'a str,
    spans: Vec<Range<usize>>,
}

fn is_han(c: char) -> bool {
    matches!(c as u32, 0x3400..=0x4dbf | 0x4e00..=0x9fff | 0x20000..=0x323af)
}

impl<'a> Transcript<'a> {
    fn new(text: &'a str) -> Option<Self> {
        if text.len() > MAX_BYTES {
            return None;
        }
        let mut spans: Vec<Range<usize>> = Vec::new();
        let mut word_end = None;
        for (start, c) in text.char_indices().filter(|&(_, c)| !c.is_whitespace()) {
            let end = start + c.len_utf8();
            // Keep Latin words, identifiers and numbers intact. Han characters can be aligned
            // individually, but a disputed region is voted on as a single span.
            let word = (c.is_alphanumeric() && !is_han(c)) || c == '_';
            if word && word_end == Some(start) {
                spans.last_mut().unwrap().end = end;
            } else {
                spans.push(start..end);
                if spans.len() > MAX_TOKENS {
                    return None;
                }
            }
            word_end = word.then_some(end);
        }
        (!spans.is_empty()).then_some(Self { text, spans })
    }

    fn token(&self, i: usize) -> &'a str {
        &self.text[self.spans[i].clone()]
    }

    fn tokens(&self) -> Vec<&'a str> {
        (0..self.spans.len()).map(|i| self.token(i)).collect()
    }

    fn between(&self, left: usize, right: usize) -> &'a str {
        &self.text[self.spans[left].end..self.spans[right].start]
    }
}

/// Finds exact matches that every minimum-cost alignment must use. A repeated token can
/// often be matched at several offsets; it is unsafe to use it as an edit boundary.
fn stable_matches(base: &[&str], other: &[&str]) -> Vec<Option<usize>> {
    let (n, m) = (base.len(), other.len());
    if base == other {
        return (0..n).map(Some).collect();
    }
    let at = |i, j| i * (m + 1) + j;
    let mut suffix = vec![0u16; (n + 1) * (m + 1)];
    for i in (0..=n).rev() {
        for j in (0..=m).rev() {
            suffix[at(i, j)] = match (i == n, j == m) {
                (true, _) => (m - j) as u16,
                (_, true) => (n - i) as u16,
                _ => (1 + suffix[at(i + 1, j)])
                    .min(1 + suffix[at(i, j + 1)])
                    .min(u16::from(base[i] != other[j]) + suffix[at(i + 1, j + 1)]),
            };
        }
    }

    // Walk only optimal paths. For each base token, count the distinct edges consuming it.
    let mut reachable = vec![false; m + 1];
    let mut next = vec![false; m + 1];
    let mut matches = Vec::with_capacity(n);
    reachable[0] = true;
    for i in 0..n {
        let mut unique = None;
        let mut edges = 0;
        for j in 0..=m {
            if !reachable[j] {
                continue;
            }
            let cost = suffix[at(i, j)];
            if j < m && cost == 1 + suffix[at(i, j + 1)] {
                reachable[j + 1] = true;
            }
            if cost == 1 + suffix[at(i + 1, j)] {
                next[j] = true;
                edges += 1;
            }
            if j < m {
                let equal = base[i] == other[j];
                if cost == u16::from(!equal) + suffix[at(i + 1, j + 1)] {
                    next[j + 1] = true;
                    edges += 1;
                    if equal {
                        unique = Some(j);
                    }
                }
            }
        }
        matches.push(if edges == 1 { unique } else { None });
        std::mem::swap(&mut reachable, &mut next);
        next.fill(false);
    }
    matches
}

fn sensitive(text: &str) -> bool {
    text.chars().any(|c| {
        (!c.is_alphabetic() && !c.is_whitespace())
            || "零〇一二三四五六七八九十百千万亿两不没无勿未别否非".contains(c)
    }) || text.split(|c: char| !c.is_alphanumeric()).any(|word| {
        [
            "no", "not", "never", "without", "don", "doesn", "didn", "can", "couldn", "won",
        ]
        .iter()
        .any(|&negation| word.eq_ignore_ascii_case(negation))
    })
}

fn split_sentence_end<'a, 'b>(tokens: &'a [&'b str]) -> (&'a [&'b str], Option<char>) {
    match tokens {
        [.., prev, last] if prev.ends_with(is_han) => {
            let mark = match *last {
                "。" | "." => '.',
                "？" | "?" => '?',
                "！" | "!" => '!',
                _ => return (tokens, None),
            };
            (&tokens[..tokens.len() - 1], Some(mark))
        }
        _ => (tokens, None),
    }
}

fn agrees_on_spacing(a: &Transcript<'_>, b: &Transcript<'_>, count: usize) -> bool {
    (1..count).all(|i| {
        a.between(i - 1, i) == b.between(i - 1, i)
            || ((a.token(i - 1).ends_with(is_han) || a.token(i).starts_with(is_han))
                && !sensitive(a.token(i - 1))
                && !sensitive(a.token(i)))
    })
}

// Only fold Chinese pauses between Han characters and spaces beside an Arabic number.
// Keep decimal points, signs, identifier boundaries and every other character verbatim.
fn comparison_body(text: &str) -> (String, Option<char>) {
    let mut chars = text.trim().chars().peekable();
    let mut body = String::new();
    let mut prev = ' ';
    while let Some(c) = chars.next() {
        if let Some(&next) = chars.peek() {
            if (c == '，' && is_han(prev) && is_han(next))
                || (c == ' '
                    && ((is_han(prev) && next.is_ascii_digit())
                        || (prev.is_ascii_digit() && is_han(next))))
            {
                continue;
            }
        } else if is_han(prev) && matches!(c, '。' | '？' | '！') {
            return (body, Some(c));
        }
        body.push(c);
        prev = c;
    }
    (body, None)
}

// Resolve a limit vs. a launch only next to a stated duration. Never rewrite a transcript.
fn duration_limit(body: &str) -> Option<String> {
    let (before, after) = body.split_once("上限")?;
    if ![
        "等待",
        "耗时",
        "时长",
        "间隔",
        "延迟",
        "时间",
        "用时",
        "超时",
        "时长的",
        "时间的",
    ]
    .iter()
    .any(|term| before.ends_with(term))
    {
        return None;
    }
    let amount = ["默认为", "默认是", "默认", "设置为", "设为", "为", "是", ""]
        .into_iter()
        .find_map(|prefix| after.strip_prefix(prefix))?;
    let unit = amount.trim_start_matches(|c: char| c.is_ascii_digit() || c == '.');
    let number = &amount[..amount.len() - unit.len()];
    if number.parse::<f64>().is_err()
        || !["毫秒", "秒", "分钟", "小时"]
            .iter()
            .any(|u| unit.starts_with(u))
    {
        return None;
    }
    Some(format!("{before}上线{after}"))
}

fn formatted_original(texts: &[&str]) -> Option<usize> {
    let rows: Vec<_> = texts.iter().map(|s| comparison_body(s)).collect();
    let mut target = &rows[0].0;
    if !rows.iter().all(|(body, _)| body == target) {
        // Require two independent transcriptions of the contextual reading and
        // agreement everywhere else, including the literal number and unit.
        target = &rows.iter().find(|(s, _)| s.contains("上限"))?.0;
        let alternative = duration_limit(target)?;
        if rows.iter().filter(|(body, _)| body == target).count() < 2
            || rows
                .iter()
                .any(|(body, _)| body != target && *body != alternative)
        {
            return None;
        }
    }
    let marks: Vec<_> = rows.iter().filter_map(|(_, mark)| *mark).collect();
    let end = if marks.is_empty() {
        None
    } else {
        Some(
            *marks
                .iter()
                .find(|m| marks.iter().filter(|n| n == m).count() > marks.len() / 2)?,
        )
    };
    rows.iter()
        .position(|(body, mark)| body == target && *mark == end)
}

/// Inputs are ready, viable transcripts from distinct channels, preferred first.
/// Failed, filtered and pending channels still count toward `active_channels`.
/// Set `allow_fusion` once all channels have finished or their wait budget is exhausted.
pub fn finalize(
    texts: &[&str],
    active_channels: usize,
    allow_fusion: bool,
) -> Option<Finalization> {
    if texts.len() < 2 || texts.len() > active_channels || active_channels > MAX_CHANNELS {
        return None;
    }
    let required = active_channels / 2 + 1;
    if texts.len() < required {
        return None;
    }
    let parsed = texts
        .iter()
        .map(|text| Transcript::new(text))
        .collect::<Option<Vec<_>>>()?;
    let tokens: Vec<_> = parsed.iter().map(Transcript::tokens).collect();
    let base = &parsed[0];
    let (reference, _) = split_sentence_end(&tokens[0]);
    let mut marked = None;
    if tokens
        .iter()
        .zip(&parsed)
        .enumerate()
        .all(|(i, (row, parsed))| {
            let (body, mark) = split_sentence_end(row);
            if let Some(mark) = mark {
                let (_, first_mark) = *marked.get_or_insert((i, mark));
                if mark != first_mark {
                    return false;
                }
            }
            body == reference && agrees_on_spacing(base, parsed, reference.len())
        })
    {
        // Keep an explicit end mark if another channel omitted it.
        return Some(Finalization::Original(marked.map_or(0, |(i, _)| i)));
    }
    if !allow_fusion || texts.len() < 3 {
        return None;
    }

    if let Some(i) = formatted_original(texts) {
        return Some(Finalization::Original(i));
    }

    let columns: Vec<_> = tokens
        .iter()
        .map(|row| stable_matches(&tokens[0], row))
        .collect();
    let anchors: Vec<usize> = (0..tokens[0].len())
        .filter(|&i| columns.iter().all(|row| row[i].is_some()))
        .collect();
    // Require most of each transcript to agree and avoid speculative edits at either edge.
    if anchors.len() < 3
        || tokens.iter().any(|row| anchors.len() * 3 < row.len() * 2)
        || columns.iter().zip(&tokens).any(|(row, tokens)| {
            row[anchors[0]] != Some(0) || row[*anchors.last().unwrap()] != Some(tokens.len() - 1)
        })
    {
        return None;
    }

    let mut text = String::with_capacity(base.text.len());
    let mut cursor = 0;
    let mut changed_spans = 0;
    for pair in anchors.windows(2) {
        let (left, right) = (pair[0], pair[1]);
        let bounds: Vec<_> = columns
            .iter()
            .map(|row| (row[left].unwrap(), row[right].unwrap()))
            .collect();
        if bounds.iter().all(|&(l, r)| l + 1 == r) {
            if spans_have_sensitive_spacing(&parsed, &bounds) {
                return None;
            }
            continue;
        }
        if bounds.iter().any(|&(l, r)| r - l - 1 > MAX_SPAN_TOKENS) {
            return None;
        }
        let spans: Vec<_> = parsed
            .iter()
            .zip(&bounds)
            .map(|(p, &(l, r))| p.between(l, r))
            .collect();
        // Do not majority-vote away a unit immediately after a numeral.
        if base.token(left).ends_with(|c: char| c.is_ascii_digit())
            || spans.iter().any(|span| sensitive(span))
        {
            return None;
        }
        // Vote for full spans to avoid inventing a word from several minority fragments.
        // Count literal forms so punctuation and letter case retain their meaning.
        let winner = spans
            .iter()
            .copied()
            .find(|span| spans.iter().filter(|s| *s == span).count() >= required)?;
        if winner != spans[0] {
            text.push_str(&base.text[cursor..base.spans[left].end]);
            text.push_str(winner);
            cursor = base.spans[right].start;
            changed_spans += 1;
        }
    }
    text.push_str(&base.text[cursor..]);
    if let Some(i) = texts.iter().position(|&original| original == text) {
        Some(Finalization::Original(i))
    } else {
        Some(Finalization::Fused {
            text,
            changed_spans,
        })
    }
}

fn spans_have_sensitive_spacing(parsed: &[Transcript<'_>], bounds: &[(usize, usize)]) -> bool {
    let (l, r) = bounds[0];
    let a = &parsed[0];
    (sensitive(a.token(l)) || sensitive(a.token(r)) || (!is_han_edge(a.token(l), a.token(r))))
        && parsed
            .iter()
            .zip(bounds)
            .any(|(p, &(left, right))| p.between(left, right) != a.between(l, r))
}

fn is_han_edge(left: &str, right: &str) -> bool {
    left.ends_with(is_han) || right.starts_with(is_han)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aligns_mixed_language_spans_and_preserves_punctuation() {
        let a = "请帮我用 Codex 修改一下给他布上面的语音项目。";
        let b = "请帮我用扣带克斯修改一下 GitHub 上面的语音项目。";
        let c = "请帮我用 Codex 修改一下 GitHub 上面的语音项木。";
        for rows in [[a, b, c], [b, c, a], [c, a, b]] {
            assert_eq!(
                finalize(&rows, 3, true),
                Some(Finalization::Fused {
                    text: "请帮我用 Codex 修改一下 GitHub 上面的语音项目。".into(),
                    changed_spans: 1,
                })
            );
        }
        assert_eq!(finalize(&[a, b, c], 5, true), None);
        assert_eq!(finalize(&[a, b, c], 3, false), None);
    }

    #[test]
    fn early_consensus_requires_majority_of_active_channels() {
        let a = "请检查项目设置。";
        let b = "请检查项目设置";
        assert_eq!(finalize(&[a, b], 3, false), Some(Finalization::Original(0)));
        assert_eq!(finalize(&[a, b], 4, false), None);
    }

    #[test]
    fn missing_chinese_end_mark_keeps_the_original_punctuation() {
        let bare = "测试现在本地处理效果怎么样";
        let question = "测试现在本地处理效果怎么样？";
        let ascii_question = "测试现在本地处理效果怎么样?";
        let statement = "测试现在本地处理效果怎么样。";
        assert_eq!(
            finalize(&[bare, question, ascii_question], 5, false),
            Some(Finalization::Original(1))
        );
        assert_eq!(finalize(&[bare, question, ascii_question], 6, true), None);
        assert_eq!(finalize(&[bare, question, statement], 3, true), None);
        assert_eq!(
            finalize(&["请检查设置", "请检查设置！"], 2, true),
            Some(Finalization::Original(1))
        );
        assert_eq!(finalize(&["请检查设置", "请！检查设置"], 2, true), None);
        assert_eq!(finalize(&["x.y", "x.y?"], 2, true), None);
    }

    #[test]
    fn protects_numbers_negation_and_meaningful_ascii_punctuation() {
        for (a, b) in [
            ("余额是3.14元请核对", "余额是314元请核对"),
            ("请在三点前提交确认", "请在五点前提交确认"),
            ("请确认可以提交申请", "请确认不可以提交申请"),
            ("请再次确认费率是5%再操作", "请再次确认费率是15%再操作"),
            ("当前是-5度请核对", "当前是5度请核对"),
            ("等待上限是3秒后继续", "等待上限是3分钟后继续"),
        ] {
            assert_eq!(finalize(&[a, a, b], 3, true), None, "{a} / {b}");
        }
        assert_eq!(finalize(&["foo-bar", "foobar"], 2, true), None);
        assert_eq!(duration_limit("产品上限3小时后"), None);
        assert_eq!(finalize(&["x= -1", "x=-1"], 2, true), None);
    }

    #[test]
    fn abstains_on_tied_spans_missing_tails_and_large_divergence() {
        let a = "请去会议室讨论架构方案";
        let b = "请去会议室讨论设计方案";
        let c = "请去会议室讨论部署方案";
        assert_eq!(finalize(&[a, b], 2, true), None);
        assert_eq!(finalize(&[a, b, c], 3, true), None);
        assert_eq!(finalize(&[a, a, "请去会议室讨论"], 3, true), None);
        assert_eq!(finalize(&[a, a, "下周末去动物园吧"], 3, true), None);
    }

    #[test]
    fn formatting_preserves_numbers_and_requires_context_for_homophones() {
        let a = "请把等待上限设为 1.5 秒，谢谢。";
        let b = "请把等待上限设为1.5秒谢谢";
        let c = "请把等待上线设为1.5秒谢谢";
        assert_eq!(
            finalize(&[c, a, b, c], 5, true),
            Some(Finalization::Original(1))
        );
        assert_eq!(
            finalize(&[b, a, b], 3, true),
            Some(Finalization::Original(1))
        );
        assert_eq!(finalize(&[a, b, c], 5, false), None);
        for other in [
            "请把等待上限设为15秒谢谢",
            "请把等待上限设为1.5分谢谢",
            "请不要把等待上限设为1.5秒谢谢",
        ] {
            assert_eq!(finalize(&[a, b, other], 3, true), None);
        }
        assert_eq!(
            finalize(
                &["项目上线，谢谢。", "项目上限谢谢", "项目上线谢谢"],
                3,
                true
            ),
            None
        );
    }

    #[test]
    fn ambiguous_repetition_is_not_an_anchor() {
        let a = ["请", "看", "看", "看", "这", "里"];
        let b = ["请", "看", "看", "这", "里"];
        assert_eq!(
            stable_matches(&a, &b),
            vec![Some(0), None, None, None, Some(3), Some(4)]
        );
    }
}
