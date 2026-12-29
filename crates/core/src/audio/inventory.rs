//! Compare routable inputs only. Keep physical IDs to distinguish identical labels.
use std::collections::BTreeMap;
#[derive(Default, PartialEq, Eq)]
pub(super) struct Inventory {
    pub primary: Option<u32>,
    sources: BTreeMap<u32, (String, Vec<u32>)>,
}
impl Inventory {
    pub fn new(primary: Option<u32>) -> Self {
        Self {
            primary,
            sources: BTreeMap::new(),
        }
    }
    pub fn observe(&mut self, id: u32, lanes: Vec<u32>, label: impl FnOnce() -> Option<String>) {
        if lanes.iter().any(|v| *v != 0)
            && let Some(name) = label()
        {
            self.sources.insert(id, (name, lanes));
        }
    }
    pub fn names(&self) -> Vec<String> {
        self.sources
            .values()
            .map(|(name, _)| name.clone())
            .collect()
    }
    pub fn update(self, last: &mut Option<Self>) -> Option<Vec<String>> {
        if last.as_ref() == Some(&self) {
            return None;
        }
        let labels = self.names();
        *last = Some(self);
        Some(labels)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn late_bluetooth_input_and_route_changes_emit_once() {
        let mut prev = None;
        let mut scan = |id, lanes, primary| {
            let mut inputs = Inventory::new(Some(primary));
            inputs.observe(98, vec![], || panic!("output name queried"));
            inputs.observe(id, lanes, || Some("Headset".into()));
            inputs.update(&mut prev)
        };
        assert_eq!(scan(7, vec![0], 0), Some(vec![]));
        assert_eq!(scan(7, vec![], 0), None);
        assert_eq!(scan(7, vec![0, 1], 0), Some(vec!["Headset".into()]));
        assert_eq!(scan(7, vec![0, 1], 0), None);
        assert!(scan(7, vec![0, 1], 7).is_some());
        assert!(scan(8, vec![0, 1], 7).is_some());
        assert!(scan(8, vec![2], 7).is_some());
        assert_eq!(scan(8, vec![0], 0), Some(vec![]));
    }
}
