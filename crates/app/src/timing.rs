//! In-memory timings only. No text, device names or wall-clock timestamps.
use std::collections::VecDeque;
use std::time::{Duration, Instant};

pub const LIMIT: usize = 100;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Route {
    Paste,
    Stream,
    Automatic,
    Manual,
}

impl Route {
    pub const ALL: [Self; 4] = [Self::Paste, Self::Stream, Self::Automatic, Self::Manual];
    pub fn label(self) -> &'static str {
        match self {
            Self::Paste => "单路粘贴",
            Self::Stream => "单路流式",
            Self::Automatic => "多路自动",
            Self::Manual => "多路手选（含选择时间）",
        }
    }
}

pub struct Trace {
    epoch: u64,
    start: Instant,
    first_level: Option<Duration>,
    first_partial: Option<Duration>,
    stop: Option<Instant>,
}

impl Trace {
    pub fn new(epoch: u64) -> Self {
        Self {
            epoch,
            start: Instant::now(),
            first_level: None,
            first_partial: None,
            stop: None,
        }
    }
    pub fn level(&mut self) {
        self.first_level.get_or_insert_with(|| self.start.elapsed());
    }
    pub fn partial(&mut self) {
        self.first_partial
            .get_or_insert_with(|| self.start.elapsed());
    }
    pub fn stop(&mut self) {
        // A resume preserves the first preview but replaces the stop time.
        self.stop = Some(Instant::now());
    }
    pub fn submit(self, route: Route) -> Option<Submission> {
        Some(Submission {
            epoch: self.epoch,
            route,
            first_level: self.first_level,
            first_partial: self.first_partial,
            stop: self.stop?,
            submitted: Instant::now(),
        })
    }
}

pub struct Submission {
    epoch: u64,
    route: Route,
    first_level: Option<Duration>,
    first_partial: Option<Duration>,
    stop: Instant,
    submitted: Instant,
}

impl Submission {
    pub fn finish(self) -> Sample {
        let now = Instant::now();
        Sample {
            epoch: self.epoch,
            route: self.route,
            values: [
                self.first_level,
                self.first_partial,
                Some(self.submitted - self.stop),
                Some(now - self.submitted),
                Some(now - self.stop),
            ],
        }
    }
}

pub const METRICS: [&str; 5] = [
    "启动至首个电平",
    "启动至首次预览",
    "停录至提交",
    "文字交付",
    "停录至交付完成",
];

#[derive(Clone, Debug)]
pub struct Sample {
    epoch: u64,
    route: Route,
    values: [Option<Duration>; METRICS.len()],
}

#[derive(Default)]
pub struct Statistics {
    enabled: bool,
    epoch: u64,
    groups: [VecDeque<Sample>; Route::ALL.len()],
}

impl Statistics {
    pub fn enabled(&self) -> bool {
        self.enabled
    }

    // A paste already queued before a reset may still complete after it.
    pub fn reset(&mut self, enabled: bool) -> Option<u64> {
        self.enabled = enabled;
        self.epoch = self.epoch.wrapping_add(1);
        for group in &mut self.groups {
            group.clear();
        }
        enabled.then_some(self.epoch)
    }

    pub fn push(&mut self, sample: Sample) -> bool {
        if !self.enabled || sample.epoch != self.epoch {
            return false;
        }
        let group = &mut self.groups[sample.route as usize];
        if group.len() == LIMIT {
            group.pop_front();
        }
        group.push_back(sample);
        true
    }

    pub fn groups(&self) -> impl Iterator<Item = (Route, &VecDeque<Sample>)> {
        Route::ALL
            .into_iter()
            .zip(&self.groups)
            .filter(|(_, group)| !group.is_empty())
    }
}

pub struct Summary {
    pub count: usize,
    pub last: Option<Duration>,
    pub p50: Option<Duration>,
    pub p95: Option<Duration>,
    pub p99: Option<Duration>,
}

impl Summary {
    pub fn for_metric(group: &VecDeque<Sample>, metric: usize) -> Self {
        let mut values: Vec<_> = group.iter().filter_map(|s| s.values[metric]).collect();
        values.sort_unstable();
        let count = values.len();
        let rank = |p: usize| values[(count * p).div_ceil(100) - 1];
        Self {
            count,
            last: group.back().and_then(|s| s.values[metric]),
            p50: (count > 0).then(|| rank(50)),
            p95: (count >= 20).then(|| rank(95)),
            p99: (count >= 100).then(|| rank(99)),
        }
    }
}

#[cfg(feature = "screenshots")]
impl Statistics {
    pub fn preview_sample(&self, index: u64) -> Sample {
        Sample {
            epoch: self.epoch,
            route: Route::Paste,
            values: [38, 460 + index, 150 + index, 42, 192 + index]
                .map(|ms| Some(Duration::from_millis(ms))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(epoch: u64, route: Route, ms: u64) -> Sample {
        Sample {
            epoch,
            route,
            values: [Some(Duration::from_millis(ms)); METRICS.len()],
        }
    }

    #[test]
    fn reset_and_disable_invalidate_in_flight_pastes() {
        let mut stats = Statistics::default();
        assert!(!stats.enabled());
        assert!(!stats.push(sample(0, Route::Paste, 30)));
        let first = stats.reset(true).unwrap();
        assert!(stats.push(sample(first, Route::Manual, 90)));
        let second = stats.reset(true).unwrap();
        assert!(!stats.push(sample(first, Route::Paste, 10)));
        assert!(stats.groups().next().is_none());
        assert!(stats.push(sample(second, Route::Automatic, 40)));
        assert_eq!(stats.reset(false), None);
        assert!(!stats.push(sample(second, Route::Automatic, 50)));
        assert!(stats.groups().next().is_none());
    }

    #[test]
    fn percentiles_are_per_route_rolling_and_skip_missing_previews() {
        let mut stats = Statistics::default();
        let epoch = stats.reset(true).unwrap();
        stats.push(sample(epoch, Route::Manual, 20_000));
        stats.push(sample(epoch, Route::Automatic, 10_000));
        for ms in (1..=100).rev() {
            let mut entry = sample(epoch, Route::Automatic, ms);
            if ms <= 81 {
                entry.values[1] = None;
            }
            stats.push(entry);
        }
        let mut groups = stats.groups();
        let (route, group) = groups.next().unwrap();
        assert_eq!(route, Route::Automatic);
        assert_eq!(group.len(), 100);
        let total = Summary::for_metric(group, 4);
        let ms = |value| Some(Duration::from_millis(value));
        assert_eq!(
            (total.last, total.p50, total.p95, total.p99),
            (ms(1), ms(50), ms(95), ms(99))
        );
        let partial = Summary::for_metric(group, 1);
        assert_eq!(partial.count, 19);
        assert_eq!(
            (partial.last, partial.p50, partial.p95, partial.p99),
            (None, ms(91), None, None)
        );
        assert_eq!(groups.next().unwrap().1.len(), 1);
        let boundary: VecDeque<_> = (1..=20).map(|i| sample(epoch, route, i)).collect();
        let twenty = Summary::for_metric(&boundary, 1);
        assert_eq!((twenty.count, twenty.p95, twenty.p99), (20, ms(19), None));
        let missing = VecDeque::from([Sample {
            epoch,
            route,
            values: [None; METRICS.len()],
        }]);
        assert!(Summary::for_metric(&missing, 0).p50.is_none());
    }

    #[test]
    fn first_events_are_preserved_and_only_last_stop_contributes_to_wait() {
        assert!(Trace::new(1).submit(Route::Paste).is_none());
        let mut trace = Trace::new(1);
        trace.level();
        trace.partial();
        let expected = [trace.first_level, trace.first_partial];
        trace.start -= Duration::from_secs(3);
        trace.stop = Some(trace.start);
        trace.level();
        trace.partial();
        trace.stop();
        let stop = trace.stop.unwrap();
        let submitted = trace.submit(Route::Stream).unwrap();
        let wait = submitted.submitted - stop;
        let result = submitted.finish();
        assert_eq!(result.values[..2], expected);
        assert_eq!(result.values[2], Some(wait));
        assert_eq!(result.values[4], Some(wait + result.values[3].unwrap()));
    }
}
