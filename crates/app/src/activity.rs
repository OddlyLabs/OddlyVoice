//! Daily counts of successfully sent dictations. No transcripts are kept here.
use jiff::{ToSpan, Zoned, civil::Date};
use oddly_core::util::write_file_atomic;
use std::{collections::BTreeMap, fs, io, path::PathBuf, sync::Arc};

pub const WEEKS: usize = 53;
const LEVEL_THRESHOLDS: [u32; 5] = [1, 6, 12, 18, 25];

#[derive(Clone, Debug, Default)]
pub struct SentActivity(Arc<BTreeMap<Date, u32>>);

impl SentActivity {
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn count(&self, date: Date) -> u32 {
        self.0.get(&date).copied().unwrap_or_default()
    }

    pub fn dates(today: Date, weeks: usize) -> impl Iterator<Item = Date> {
        Self::start(today, weeks)
            .series(1.day())
            .take_while(move |&date| date <= today)
    }

    fn start(today: Date, weeks: usize) -> Date {
        today - (((weeks - 1) as i32) * 7 + today.weekday().to_monday_zero_offset() as i32).days()
    }
}

pub fn today() -> Date {
    Zoned::now().date()
}

pub fn level(count: u32) -> usize {
    LEVEL_THRESHOLDS.partition_point(|&threshold| count >= threshold)
}

#[derive(Default)]
pub struct SentActivityStore {
    activity: SentActivity,
    path: Option<PathBuf>,
}

impl SentActivityStore {
    pub fn open(path: PathBuf) -> Self {
        Self::load(path.clone()).unwrap_or_else(|_| {
            crate::diagnostics::record(crate::diagnostics::Event::SaveFailed);
            Self {
                path: Some(path),
                ..Self::default()
            }
        })
    }

    fn load(path: PathBuf) -> io::Result<Self> {
        let mut counts: BTreeMap<Date, u32> = match fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes)?,
            Err(err) if err.kind() == io::ErrorKind::NotFound => BTreeMap::new(),
            Err(err) => return Err(err),
        };
        let earliest = SentActivity::start(today(), WEEKS);
        counts.retain(|date, _| *date >= earliest);
        Ok(Self {
            activity: SentActivity(Arc::new(counts)),
            path: Some(path),
        })
    }

    pub fn snapshot(&self) -> SentActivity {
        self.activity.clone()
    }

    pub fn record(&mut self, date: Date) -> io::Result<()> {
        let counts = Arc::make_mut(&mut self.activity.0);
        let earliest = SentActivity::start(date, WEEKS);
        counts.retain(|day, _| *day >= earliest);
        let count = counts.entry(date).or_default();
        *count = count.saturating_add(1);
        self.save()
    }

    pub fn clear(&mut self) -> io::Result<()> {
        self.activity = SentActivity::default();
        self.save()
    }

    fn save(&self) -> io::Result<()> {
        if let Some(path) = &self.path {
            write_file_atomic(path, &serde_json::to_vec(self.activity.0.as_ref())?)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jiff::civil::{Weekday, date};

    #[test]
    fn calendar_has_whole_weeks_before_today_and_includes_leap_day() {
        let today = date(2024, 3, 1);
        let dates: Vec<_> = SentActivity::dates(today, 2).collect();
        assert_eq!(dates[0].weekday(), Weekday::Monday);
        assert_eq!(dates[7], date(2024, 2, 26));
        assert_eq!(dates[10], date(2024, 2, 29));
        assert_eq!(dates.last(), Some(&today));
        assert_eq!(SentActivity::dates(date(2024, 3, 3), WEEKS).count(), 371);
    }

    #[test]
    fn intensity_increases_at_each_threshold() {
        assert_eq!(
            [0, 1, 5, 6, 11, 12, 17, 18, 24, 25].map(level),
            [0, 1, 1, 2, 2, 3, 3, 4, 4, 5]
        );
    }

    #[test]
    fn daily_counts_survive_reloading_and_clear_on_disk() -> anyhow::Result<()> {
        let path = std::env::temp_dir().join(format!(
            "oddlyvoice-activity-test-{}-{}.json",
            std::process::id(),
            oddly_core::util::now_ms()
        ));
        let today = today();
        let previous_day = today - 1.day();
        let mut store = SentActivityStore::load(path.clone())?;
        store.record(today - 400.days())?;
        store.record(previous_day)?;
        let previous = store.snapshot();
        store.record(today)?;
        store.record(today)?;
        assert_eq!(previous.count(today), 0);
        let mut restored = SentActivityStore::load(path.clone())?;
        assert_eq!(restored.snapshot().count(today), 2);
        assert_eq!(restored.snapshot().count(previous_day), 1);
        assert_eq!(restored.snapshot().count(today - 400.days()), 0);
        restored.clear()?;
        assert_eq!(fs::read_to_string(&path)?, "{}");
        fs::remove_file(path)?;
        Ok(())
    }
}
