//! 内存识别历史：只存内存、退出清空，支持在设置页和候选框（Tab）中找回并复制/重贴
use oddly_core::util::now_ms;
use serde::Serialize;
use std::collections::VecDeque;
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum Delivery {
    Sent,
    Draft,
    Copied,
    Incomplete,
}

impl Delivery {
    pub fn label(self) -> &'static str {
        match self {
            Self::Sent => "已发送输入",
            Self::Draft => "已入草稿",
            Self::Copied => "仅复制",
            Self::Incomplete => "未完成",
        }
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryItem {
    pub id: u64,
    pub text: String,
    pub provider_id: String,
    pub provider_name: String,
    pub provider_icon: String,
    pub ts: u64,
    pub delivery: Delivery,
}

/// 快照只共享不可变条目。UI 仍持有旧快照时，更新只复制引用，不复制整段听写文本。
pub type HistorySnapshot = Arc<VecDeque<Arc<HistoryItem>>>;

#[derive(Clone, Debug, Default)]
pub struct HistoryStore {
    next_id: u64,
    items: HistorySnapshot,
}

impl HistoryStore {
    pub fn push(
        &mut self,
        text: String,
        provider_id: String,
        provider_name: String,
        provider_icon: String,
        delivery: Delivery,
        limit: usize,
    ) {
        if text.trim().is_empty() || limit == 0 {
            return;
        }
        self.next_id = self.next_id.wrapping_add(1);
        let items = Arc::make_mut(&mut self.items);
        items.push_front(Arc::new(HistoryItem {
            id: self.next_id,
            text,
            provider_id,
            provider_name,
            provider_icon,
            ts: now_ms(),
            delivery,
        }));
        items.truncate(limit);
    }

    pub fn truncate(&mut self, limit: usize) {
        if self.items.len() > limit {
            Arc::make_mut(&mut self.items).truncate(limit);
        }
    }

    pub fn clear(&mut self) {
        self.items = HistorySnapshot::default();
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn get(&self, index: usize) -> Option<&Arc<HistoryItem>> {
        self.items.get(index)
    }

    /// O(1) 共享只读快照（避免候选框上下按键或高频重绘反复深拷贝历史条目）
    pub fn snapshot(&self) -> HistorySnapshot {
        self.items.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retained_snapshots_stay_immutable_share_text_and_never_reuse_cleared_ids() {
        let mut store = HistoryStore::default();
        let mut last_id = 0;
        for limit in [1, 2, 100, 3, 0, 8] {
            for i in 0..150 {
                let old = store.snapshot();
                let before = old.len();
                let text = if i % 5 == 0 { "  " } else { "多字节🍎" };
                store.push(
                    text.into(),
                    "id".into(),
                    "渠道".into(),
                    "cloud".into(),
                    Delivery::Draft,
                    limit,
                );
                assert_eq!(old.len(), before);
                if text.trim().is_empty() || limit == 0 {
                    assert!(Arc::ptr_eq(&old, &store.snapshot()));
                    continue;
                }
                last_id += 1;
                assert_eq!(store.len(), limit.min(before + 1));
                assert_eq!(store.get(0).unwrap().id, last_id);
                for (previous, new) in old.iter().zip(store.snapshot().iter().skip(1)) {
                    assert!(Arc::ptr_eq(previous, new));
                }
            }
            let old = store.snapshot();
            store.truncate(limit / 2);
            assert_eq!(store.len(), old.len().min(limit / 2));
            store.clear();
            assert!(store.is_empty());
            assert_eq!(old.len(), limit);
        }
    }
}
