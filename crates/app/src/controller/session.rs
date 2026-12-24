use super::models::{FinalizedRow, HoverTarget, JevStatus, Row, RowState};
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
    pub error: Option<String>,
}

impl Segments {
    pub fn start(&mut self) -> usize {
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

    pub fn done(&mut self, i: usize, res: Result<String, String>, keep_partial: bool) {
        let Some(part) = self.parts.get_mut(i) else {
            return;
        };
        if part.done {
            return;
        }
        part.done = true;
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
    }

    /// 超时会中止该行所有仍在运行的识别任务，保留此前已定稿的分段。
    pub fn expire_pending(&mut self) {
        for i in self.expired_before..self.parts.len() {
            if !self.parts[i].done {
                self.replace(i, "");
                self.parts[i].done = true;
            }
        }
        self.expired_before = self.parts.len();
    }

    pub fn is_expired(&self, i: usize) -> bool {
        i < self.expired_before
    }

    pub fn cancel_pending_tail(&mut self) {
        if let Some(i) = self.parts.len().checked_sub(1) {
            self.done(i, Ok(String::new()), false);
        }
    }

    pub fn finished(&self) -> bool {
        self.parts.iter().all(|p| p.done)
    }

    pub fn text(&self) -> &str {
        &self.text
    }
}

pub(super) struct SingleSession {
    pub channel: String,
    pub draft: bool,
    pub started_by_hold: bool,
    pub typer: Option<Typer>,
    pub segs: Segments,
}

pub(super) struct PickSession {
    pub session_id: u64,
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
    pub jev_wait_scheduled: bool,
}

impl PickSession {
    pub fn any_pending(&self) -> bool {
        self.rows
            .iter()
            .any(|r| matches!(r.state, RowState::Listen | RowState::Wait))
    }

    pub fn abort_post_process_tasks(&mut self) {
        self.post_process_gen = self.post_process_gen.wrapping_add(1);
        for t in self.post_process_tasks.drain(..) {
            t.abort();
        }
        self.llm_started = false;
        self.jev_started = false;
        self.jev_wait_scheduled = false;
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
}
