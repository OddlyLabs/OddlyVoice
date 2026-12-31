use super::models::{FinalizedRow, HoverTarget, JevStatus, Row, RowState};
use super::punctuation::StreamingPunctuation;
use oddly_platform::{self as pf, Rect, Typer};
use std::time::Instant;
use tokio::task::JoinHandle;

struct Segment {
    end: usize,
    done: bool,
}

/// 每个分段只保存 UTF-8 结束位置，文本本身保持连续。常见的末段修订不需要重拼前文。
#[derive(Default)]
pub(super) struct Segments {
    parts: Vec<Segment>,
    text: String,
    expired_before: usize,
    pending: usize,
    pub error: Option<String>,
}

impl Segments {
    pub fn start(&mut self) -> usize {
        self.pending += 1;
        self.parts.push(Segment {
            end: self.text.len(),
            done: false,
        });
        self.parts.len() - 1
    }

    fn replace(&mut self, i: usize, text: &str) -> bool {
        let start = if i == 0 { 0 } else { self.parts[i - 1].end };
        let end = self.parts[i].end;
        if &self.text[start..end] == text {
            return false;
        }
        self.text.replace_range(start..end, text);
        for part in &mut self.parts[i..] {
            part.end = part.end - (end - start) + text.len();
        }
        true
    }

    pub fn partial(&mut self, i: usize, text: &str) -> bool {
        self.parts.get(i).is_some_and(|part| !part.done) && self.replace(i, text)
    }

    // 返回本次是否真正接收了定稿。已过期、重复或越界的回调不能触发行状态变更。
    pub fn done(&mut self, i: usize, res: Result<String, String>, keep_partial: bool) -> bool {
        let Some(part) = self.parts.get_mut(i).filter(|part| !part.done) else {
            return false;
        };
        part.done = true;
        self.pending -= 1;
        match res {
            Ok(s) if !s.is_empty() => {
                self.replace(i, &s);
            }
            other => {
                if !keep_partial {
                    self.replace(i, "");
                }
                if let Err(e) = other {
                    self.error = Some(e);
                }
            }
        }
        true
    }

    /// 只移动一次仍需保留的已定稿文本，避免逐个删除待定段导致重复搬移整个后缀。
    pub fn expire_pending(&mut self) {
        let mut start = self
            .expired_before
            .checked_sub(1)
            .map_or(0, |i| self.parts[i].end);
        let mut dest = start;
        let mut bytes = std::mem::take(&mut self.text).into_bytes();
        for part in &mut self.parts[self.expired_before..] {
            let end = part.end;
            if part.done {
                if start != dest {
                    bytes.copy_within(start..end, dest);
                }
                dest += end - start;
            }
            start = end;
            part.end = dest;
            part.done = true;
        }
        bytes.truncate(dest);
        self.text = String::from_utf8(bytes).expect("only complete UTF-8 segments were retained");
        self.pending = 0;
        self.expired_before = self.parts.len();
    }

    pub fn cancel_pending_tail(&mut self) {
        if let Some(i) = self.parts.len().checked_sub(1) {
            self.done(i, Ok(String::new()), false);
        }
    }

    pub fn finished(&self) -> bool {
        self.pending == 0
    }

    pub fn text(&self) -> &str {
        &self.text
    }
}

impl Row {
    pub(super) fn complete(
        &mut self,
        segs: &mut Segments,
        seg: usize,
        result: Result<String, String>,
        released_at: Option<Instant>,
    ) -> bool {
        if !segs.done(seg, result, false) {
            return false;
        }
        let text = segs.text();
        self.diff_segs.clear();
        if !segs.finished() {
            text.clone_into(&mut self.text);
        } else if text.is_empty() {
            self.text = segs
                .error
                .clone()
                .unwrap_or_else(|| "没有识别到内容".into());
            self.state = RowState::Error;
        } else {
            if !self.text.is_empty() && self.text != text {
                self.diff_segs = oddly_core::util::diff_segments(&self.text, text);
            }
            text.clone_into(&mut self.text);
            self.state = RowState::Final;
            self.ms = Some(released_at.map_or(0, |t| t.elapsed().as_millis() as u64));
        }
        true
    }
}

pub(super) struct SingleSession {
    pub capture_lost: bool,
    pub front: Option<pf::FrontApp>,
    pub channel: String,
    pub draft: bool,
    pub started_by_hold: bool,
    pub typer: Option<Typer>,
    pub punctuation: StreamingPunctuation,
    pub segs: Segments,
}

pub(super) struct PickSession {
    pub session_id: u64,
    pub capture_lost: bool,
    pub draft: bool,
    pub started_by_hold: bool,
    pub rows: Vec<Row>,
    pub row_segs: Vec<Segments>,
    pub sel: usize,
    pub sel_final: bool,
    pub user_picked: bool,
    pub sel_remembered: bool,
    pub choose_pending: bool,
    /// 悬停锁定行最终出错后抑制 Jev/LLM 自动接管，保留面板供用户手选
    pub suppress_auto_post_process: bool,
    pub released_at: Option<Instant>,
    pub front: Option<pf::FrontApp>,
    pub expanded: bool,
    pub caret: Option<Rect>,
    pub hover_release: bool,
    pub hover_anchor: Option<(f64, f64)>,
    pub hovered_target: Option<HoverTarget>,
    pub history_open: bool,
    pub history_sel: usize,
    pub finalized: Option<FinalizedRow>,
    /// 独立后处理代数：每次 `resume()` 递增并中止旧 LLM/Jev 任务，防止旧段落回调污染新一轮续录
    pub post_process_gen: u64,
    pub post_process_tasks: Vec<JoinHandle<()>>,
    pub llm_started: bool,
    pub jev_status: JevStatus,
    pub jev_started: bool,
    pub post_wait_scheduled: bool,
}

impl PickSession {
    pub fn pending_count(&self) -> usize {
        self.rows
            .iter()
            .filter(|r| matches!(r.state, RowState::Listen | RowState::Wait))
            .count()
    }

    pub fn final_count(&self) -> usize {
        self.rows
            .iter()
            .filter(|r| r.state == RowState::Final && !r.text.trim().is_empty())
            .count()
    }

    pub fn any_pending(&self) -> bool {
        self.pending_count() > 0
    }

    pub fn abort_post_process_tasks(&mut self) {
        self.post_process_gen = self.post_process_gen.wrapping_add(1);
        for t in self.post_process_tasks.drain(..) {
            t.abort();
        }
        self.llm_started = false;
        self.jev_started = false;
        self.post_wait_scheduled = false;
        self.jev_status = JevStatus::Idle;
    }
}

pub(super) struct CompareSession {
    pub started_at: Instant,
    pub released_at: Option<Instant>,
    pub rows: Vec<Row>,
    pub row_segs: Vec<Segments>,
}

impl CompareSession {
    pub fn any_pending(&self) -> bool {
        self.rows
            .iter()
            .any(|r| matches!(r.state, RowState::Listen | RowState::Wait))
    }
}

pub(super) enum Session {
    Idle,
    Single(SingleSession),
    Pick(Box<PickSession>),
    Compare(CompareSession),
}

impl Session {
    pub fn is_idle(&self) -> bool {
        matches!(self, Self::Idle)
    }

    pub fn is_draft(&self) -> bool {
        match self {
            Self::Single(s) => s.draft,
            Self::Pick(p) => p.draft,
            _ => false,
        }
    }

    pub fn started_by_hold(&self) -> bool {
        match self {
            Self::Single(s) => s.started_by_hold,
            Self::Pick(p) => p.started_by_hold,
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn out_of_order_multibyte_edits_keep_other_segments_and_ignore_duplicates() {
        let mut segs = Segments::default();
        let (a, b, c) = (segs.start(), segs.start(), segs.start());
        assert!(segs.partial(b, "中间"));
        assert!(!segs.partial(b, "中间"));
        assert!(segs.partial(c, "尾"));
        assert!(segs.partial(a, "前🍎"));
        assert_eq!(segs.text(), "前🍎中间尾");
        segs.done(b, Ok("B".into()), false);
        assert!(!segs.partial(b, "旧字"));
        assert!(segs.partial(a, "甲"));
        assert_eq!(segs.text(), "甲B尾");
        segs.expire_pending();
        assert_eq!(segs.text(), "B");
        let d = segs.start();
        assert!(segs.partial(d, "补充"));
        segs.cancel_pending_tail();
        assert_eq!(segs.text(), "B");
        assert!(segs.finished());
    }

    #[test]
    fn random_segment_events_match_a_plain_string_model() {
        // 可重放事件流，参考模型按段存储，每一步从头拼接。
        for seed in 0..64u64 {
            let mut rng = seed;
            let mut actual = Segments::default();
            let mut parts = Vec::<(&str, bool)>::new();
            for step in 0..300 {
                rng = rng.wrapping_mul(6364136223846793005).wrapping_add(1);
                let i = (rng >> 32) as usize % (parts.len() + 2);
                let value = ["", "词", "A", "👩‍💻", "e\u{301}", "重新识别"][(rng >> 16) as usize % 6];
                match (rng >> 8) % 10 {
                    0 | 1 => {
                        assert_eq!(actual.start(), parts.len());
                        parts.push(("", false));
                    }
                    2 => {
                        actual.expire_pending();
                        for p in &mut parts {
                            if !p.1 {
                                *p = ("", true);
                            }
                        }
                    }
                    3 => {
                        actual.cancel_pending_tail();
                        if let Some(p) = parts.last_mut().filter(|p| !p.1) {
                            *p = ("", true);
                        }
                    }
                    4..=6 => {
                        let expected = parts.get_mut(i).filter(|p| !p.1);
                        let keep = rng & 1 == 1;
                        let error = rng & 2 == 2;
                        let result = if error {
                            Err("失败".to_string())
                        } else {
                            Ok(value.into())
                        };
                        assert_eq!(actual.done(i, result, keep), expected.is_some());
                        if let Some(p) = expected {
                            if !value.is_empty() && !error {
                                p.0 = value;
                            } else if !keep {
                                p.0 = "";
                            }
                            p.1 = true;
                        }
                    }
                    _ => {
                        let expected = parts.get_mut(i).filter(|p| !p.1 && p.0 != value);
                        assert_eq!(actual.partial(i, value), expected.is_some());
                        if let Some(p) = expected {
                            p.0 = value;
                        }
                    }
                }
                assert_eq!(actual.finished(), parts.iter().all(|p| p.1));
                assert_eq!(
                    actual.text(),
                    parts.iter().map(|p| p.0).collect::<String>(),
                    "seed={seed}, step={step}"
                );
            }
        }
    }
}
