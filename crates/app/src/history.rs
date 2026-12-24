//! 内存识别历史：只存内存、退出清空，支持在设置页和候选框（Tab）中找回并复制/重贴
use oddly_core::util::now_ms;
use serde::Serialize;
use std::collections::VecDeque;
use std::sync::Arc;

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryItem {
    pub text: String,
    pub provider_id: String,
    pub provider_name: String,
    pub provider_icon: String,
    pub ts: u64,
    pub delivered: bool,
}

#[derive(Clone, Debug)]
pub struct HistoryStore {
    items: VecDeque<HistoryItem>,
    snapshot: Arc<[HistoryItem]>,
}

impl Default for HistoryStore {
    fn default() -> Self {
        Self {
            items: VecDeque::new(),
            snapshot: Arc::from(Vec::new()),
        }
    }
}

impl HistoryStore {
    fn rebuild_snapshot(&mut self) {
        self.snapshot = Arc::from(self.items.iter().cloned().collect::<Vec<_>>());
    }

    pub fn push(
        &mut self,
        text: String,
        provider_id: String,
        provider_name: String,
        provider_icon: String,
        delivered: bool,
        limit: usize,
    ) {
        if text.trim().is_empty() || limit == 0 {
            return;
        }
        self.items.push_front(HistoryItem {
            text,
            provider_id,
            provider_name,
            provider_icon,
            ts: now_ms(),
            delivered,
        });
        while self.items.len() > limit {
            self.items.pop_back();
        }
        self.rebuild_snapshot();
    }

    pub fn truncate(&mut self, limit: usize) {
        let prev = self.items.len();
        while self.items.len() > limit {
            self.items.pop_back();
        }
        if self.items.len() != prev {
            self.rebuild_snapshot();
        }
    }

    pub fn clear(&mut self) {
        if !self.items.is_empty() {
            self.items.clear();
            self.rebuild_snapshot();
        }
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    #[allow(dead_code)]
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn get(&self, index: usize) -> Option<&HistoryItem> {
        self.items.get(index)
    }

    /// O(1) 共享只读快照（避免候选框上下按键或高频重绘反复深拷贝历史条目）
    pub fn snapshot(&self) -> Arc<[HistoryItem]> {
        self.snapshot.clone()
    }
}
