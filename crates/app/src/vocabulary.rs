//! Small, opt-in personal vocabulary. Candidate text and rejected spellings are never persisted.
use oddly_core::selector::{CandidateScore, SelectionReport, normalize_text};
use serde::{Deserialize, Serialize};
use std::{cmp::Reverse, collections::BTreeMap};

pub const MAX_TERMS: usize = 100;
pub const MAX_TERM_CHARS: usize = 32;
const MIN_CONFIRMATIONS: u8 = 2;
const MAX_CANDIDATE_CHARS: usize = 512;

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Vocabulary {
    pub learn_from_choices: bool,
    pub send_to_groq: bool,
    pub terms: Vec<Term>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Term {
    pub text: String,
    pub manual: bool,
    pub confirmations: u8,
}

impl Term {
    pub fn active(&self) -> bool {
        self.manual || self.confirmations >= MIN_CONFIRMATIONS
    }
}

fn is_han(c: char) -> bool {
    matches!(c, '㐀'..='䶿' | '一'..='鿿' | '𠀀'..='𲎯')
}

fn ascii_word_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '+' | '#' | '.')
}

/// A word/short phrase, with no controls, addresses, or all-numeric values.
pub fn clean_term(raw: &str) -> Option<String> {
    let term = raw.trim();
    if term.chars().take(MAX_TERM_CHARS + 1).count() > MAX_TERM_CHARS
        || !term.chars().any(char::is_alphabetic)
        || !term
            .chars()
            .all(|c| c.is_alphanumeric() || ascii_word_char(c) || c == ' ')
    {
        return None;
    }
    Some(term.split_ascii_whitespace().collect::<Vec<_>>().join(" "))
}

impl Vocabulary {
    pub fn sanitize(&mut self) {
        let mut seen = BTreeMap::<String, Term>::new();
        for mut term in self.terms.drain(..) {
            let Some(text) = clean_term(&term.text) else {
                continue;
            };
            if !term.manual && term.confirmations == 0 {
                continue;
            }
            term.text = text;
            term.confirmations = term.confirmations.min(MIN_CONFIRMATIONS);
            let key = term.text.to_ascii_lowercase();
            if let Some(old) = seen.get_mut(&key) {
                if term.manual && !old.manual {
                    old.text = term.text;
                }
                old.manual |= term.manual;
                old.confirmations = old.confirmations.max(term.confirmations);
            } else {
                seen.insert(key, term);
            }
        }
        self.terms = seen.into_values().collect();
        self.terms
            .sort_by_key(|t| (Reverse(t.manual), Reverse(t.confirmations)));
        self.terms.truncate(MAX_TERMS);
    }

    pub fn add(&mut self, term: String) -> bool {
        let Some(term) = clean_term(&term) else {
            return false;
        };
        if let Some(existing) = self
            .terms
            .iter_mut()
            .find(|t| t.text.eq_ignore_ascii_case(&term))
        {
            existing.text = term;
            existing.manual = true;
        } else {
            if self.terms.len() == MAX_TERMS {
                let Some(i) = self.terms.iter().rposition(|t| !t.manual) else {
                    return false;
                };
                self.terms.remove(i);
            }
            self.terms.push(Term {
                text: term,
                manual: true,
                confirmations: 0,
            });
        }
        true
    }

    pub fn observe_choice(&mut self, chosen: &str, alternatives: &[&str]) {
        if !self.learn_from_choices || alternatives.is_empty() {
            return;
        }
        // Require one unambiguous new spelling across the available comparisons. Identical
        // alternatives provide no evidence. A conflicting comparison vetoes learning.
        let Some(chosen) = significant(chosen) else {
            return;
        };
        let mut found = None;
        for alternative in alternatives {
            let Some(other) = significant(alternative) else {
                return;
            };
            if chosen.chars == other.chars {
                continue;
            }
            let Some(term) = difference_term(&chosen, &other) else {
                return;
            };
            if found.is_some_and(|first: &str| first != term) {
                return;
            }
            found = Some(term);
        }
        let Some(text) = found else { return };
        if let Some(term) = self
            .terms
            .iter_mut()
            .find(|t| t.text.eq_ignore_ascii_case(text))
        {
            // Avoid accumulating evidence for inconsistent capitalization of learned terms.
            if !term.manual && term.text == text {
                term.confirmations = (term.confirmations + 1).min(MIN_CONFIRMATIONS);
            }
        } else if self.terms.len() < MAX_TERMS {
            self.terms.push(Term {
                text: text.into(),
                manual: false,
                confirmations: 1,
            });
        }
    }

    pub fn groq_terms(&self) -> Vec<String> {
        if !self.send_to_groq {
            return Vec::new();
        }
        self.terms
            .iter()
            .filter(|t| t.active())
            .map(|t| t.text.clone())
            .collect()
    }

    /// Slightly prefer a viable candidate that contains a known spelling. This only changes the
    /// suggested row in a manual picker. It never creates text or chooses a row for the user.
    pub fn prefer(&self, report: &SelectionReport, texts: &[&str]) -> Option<usize> {
        if !matches!(
            report.decision,
            oddly_core::selector::LocalDecision::Ambiguous { .. }
        ) {
            return None;
        }
        let base = report.recommended_index?;
        let min_score = report.scores.get(base)?.mbr_score - 0.05;
        let base_votes = report
            .model_candidates
            .iter()
            .find(|group| group.index == base)
            .map_or(1, |group| group.votes);
        // A known spelling can settle a tie. It must not override a larger group.
        let eligible_groups: Vec<_> = if base_votes > 1 {
            report
                .model_candidates
                .iter()
                .filter(|group| group.votes >= base_votes)
                .map(|group| normalize_text(&group.text))
                .collect()
        } else {
            Vec::new()
        };
        let hits = |index: usize| {
            self.terms
                .iter()
                .filter(|t| t.active() && contains_term(texts[index], &t.text))
                .count()
        };
        let base_hits = hits(base);
        report
            .scores
            .iter()
            .filter(|s| viable(s) && s.mbr_score >= min_score && s.index != base)
            .filter(|s| {
                eligible_groups.is_empty()
                    || eligible_groups.contains(&normalize_text(texts[s.index]))
            })
            .map(|s| (hits(s.index), s))
            .filter(|(n, _)| *n > base_hits)
            .max_by(|(a, s), (b, t)| {
                a.cmp(b)
                    .then_with(|| s.mbr_score.total_cmp(&t.mbr_score))
                    .then_with(|| t.index.cmp(&s.index))
            })
            .map(|(_, s)| s.index)
    }
}

fn viable(s: &CandidateScore) -> bool {
    !s.is_repetition && !s.is_truncated && !s.is_outlier && s.support >= 0.55
}

fn contains_term(text: &str, term: &str) -> bool {
    text.match_indices(term).any(|(start, found)| {
        let end = start + found.len();
        let starts_ascii = found.starts_with(|c: char| c.is_ascii_alphanumeric());
        let ends_ascii = found.ends_with(|c: char| c.is_ascii_alphanumeric());
        (!starts_ascii || !text[..start].ends_with(|c: char| c.is_ascii_alphanumeric() || c == '_'))
            && (!ends_ascii
                || !text[end..].starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_'))
    })
}

struct Significant<'a> {
    text: &'a str,
    chars: Vec<char>,
    offsets: Vec<(usize, usize)>,
}

fn significant(text: &str) -> Option<Significant<'_>> {
    let mut out = Significant {
        text,
        chars: Vec::new(),
        offsets: Vec::new(),
    };
    for (n, (i, ch)) in text.char_indices().enumerate() {
        if n == MAX_CANDIDATE_CHARS {
            return None;
        }
        if ch.is_alphanumeric() {
            out.chars.push(ch.to_ascii_lowercase());
            out.offsets.push((i, i + ch.len_utf8()));
        }
    }
    (!out.chars.is_empty()).then_some(out)
}

fn difference_term<'a>(chosen: &Significant<'a>, other: &Significant<'_>) -> Option<&'a str> {
    let a = &chosen.chars;
    let b = &other.chars;
    let prefix = a.iter().zip(b).take_while(|(x, y)| x == y).count();
    let suffix = a[prefix..]
        .iter()
        .rev()
        .zip(b[prefix..].iter().rev())
        .take_while(|(x, y)| x == y)
        .count();
    let (a_end, b_end) = (a.len() - suffix, b.len() - suffix);
    // Pure insertions/deletions and large differences do not identify a competing spelling.
    if prefix + suffix < 2 || prefix >= a_end || prefix >= b_end || b_end - prefix > 20 {
        return None;
    }
    let (start, end) = (chosen.offsets[prefix].0, chosen.offsets[a_end - 1].1);
    let term = &chosen.text[start..end];
    let before = chosen.text[..start].chars().next_back();
    let after = chosen.text[end..].chars().next();
    if [before, after]
        .into_iter()
        .flatten()
        .any(|c| matches!(c, '@' | '/' | '\\' | '='))
    {
        return None;
    }
    // For Han text, both sides must anchor the span. For ASCII, keep only a complete,
    // short token with a visible signal such as capitalization, and skip ordinary prose.
    let len = a_end - prefix;
    if (2..=6).contains(&len) && prefix > 0 && suffix > 0 && term.chars().all(is_han) {
        return Some(term);
    }
    let upper = term.bytes().filter(u8::is_ascii_uppercase).count();
    let adjacent_word = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '+' | '#');
    if (2..=20).contains(&len)
        && term.len() <= 24
        && (upper >= 2 || (upper == 1 && len >= 4))
        && term.bytes().any(|b| b.is_ascii_alphabetic())
        && term.bytes().filter(u8::is_ascii_digit).count() <= 2
        && term.chars().all(ascii_word_char)
        && !before.is_some_and(adjacent_word)
        && !after.is_some_and(adjacent_word)
    {
        return Some(term);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use oddly_core::selector::{Candidate, SelectorConfig, evaluate};

    #[test]
    fn opt_in_repeated_confirmations_and_cloud_share_are_independent() {
        let mut v = Vocabulary::default();
        v.observe_choice("打开 OddlyVoice", &["打开奥德利"]);
        assert!(v.terms.is_empty());
        v.learn_from_choices = true;
        v.observe_choice("打开 OddlyVoice", &["打开奥德利", "打开奥德利"]);
        assert_eq!(v.terms.len(), 1);
        assert!(!v.terms[0].active());
        v.observe_choice("打开 OddlyVoice", &["打开奥德利"]);
        assert!(v.terms[0].active());
        assert!(v.groq_terms().is_empty());
        v.send_to_groq = true;
        assert_eq!(v.groq_terms(), ["OddlyVoice"]);
        let data = serde_json::to_string(&v).unwrap();
        assert!(!data.contains("打开") && !data.contains("奥德利"));
        assert_eq!(
            serde_json::from_str::<Vocabulary>(&data)
                .unwrap()
                .groq_terms(),
            ["OddlyVoice"]
        );
    }

    #[test]
    fn skips_weak_evidence_and_can_learn_an_anchored_han_term() {
        let mut v = Vocabulary {
            learn_from_choices: true,
            ..Vocabulary::default()
        };
        for (chosen, other) in [
            ("打开 OddlyVoice", "打开 OddlyVoice。"),
            ("打开 OddlyVoice", "打开"),
            ("OddlyVoice", "奥德利"),
            ("打开 123456", "打开 123457"),
            ("打开 OddlyVoice@example.com", "打开奥德利@example.com"),
            ("我们今天很开心一起吃饭", "我们有一个特别重要的发布会要处理"),
        ] {
            v.observe_choice(chosen, &[other]);
        }
        assert!(v.terms.is_empty());
        v.observe_choice("打开 OddlyVoice", &["打开奥德利", "今天讨论版式"]);
        assert!(v.terms.is_empty());
        v.observe_choice("启动星桥服务", &["启动心乔服务"]);
        assert_eq!(v.terms[0].text, "星桥");
    }

    #[test]
    fn manual_terms_are_active_and_deduplicated_after_reload() {
        let mut v = Vocabulary {
            send_to_groq: true,
            ..Vocabulary::default()
        };
        assert!(v.add(" OddlyVoice ".into()));
        assert!(v.add("ODDLYVOICE".into()));
        assert!(!v.add("name@example.com".into()));
        assert!(!v.add("1 2 3".into()));
        v.sanitize();
        assert_eq!(v.groq_terms(), ["ODDLYVOICE"]);
    }

    #[test]
    fn favors_viable_suggestions_only_and_respects_ascii_boundaries() {
        let texts = [
            "请在部署前再次检查 AtlasX 的项目设置并确认服务状态",
            "请在部署前再次检查 AtlasY 的项目设置并确认服务状态",
        ];
        let cands = texts
            .into_iter()
            .enumerate()
            .map(|(i, text)| Candidate {
                id: i.to_string(),
                name: i.to_string(),
                text: text.into(),
                ms: None,
                pick_count: 0,
            })
            .collect::<Vec<_>>();
        let mut report = evaluate(
            &SelectorConfig {
                allow_high_consensus: false,
                ..SelectorConfig::default()
            },
            &cands,
        );
        let base = report.recommended_index.unwrap();
        let alternative = 1 - base;
        let term = if alternative == 0 { "AtlasX" } else { "AtlasY" };
        let mut v = Vocabulary::default();
        assert!(v.add(term.into()));
        assert_eq!(v.prefer(&report, &texts), Some(alternative));
        report.scores[alternative].is_truncated = true;
        assert_eq!(v.prefer(&report, &texts), None);
        assert!(!contains_term("MyAtlasX2", "AtlasX"));
        assert!(contains_term("请打开AtlasX。", "AtlasX"));
    }
}
