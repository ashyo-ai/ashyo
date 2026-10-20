use std::sync::Arc;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use uuid::Uuid;

use super::Timestamp;

#[derive(Debug, Clone, Default)]
pub struct Source(Option<Arc<Steps>>);

#[derive(Debug)]
struct Steps {
    start: i64,
    step: i64,
    origin: Instant,
    reads: AtomicI64,
    ids: AtomicU64,
}

impl Source {
    pub fn stepping(start: Timestamp, step: Duration) -> Source {
        let step = i64::try_from(step.as_micros()).expect("a step fits a timestamp");
        let (reads, ids) = (AtomicI64::new(0), AtomicU64::new(0));
        let steps = Steps { start: start.as_microsecond(), step, origin: Instant::now(), reads, ids };
        Source(Some(Arc::new(steps)))
    }

    pub fn now(&self) -> Timestamp {
        let Some(steps) = &self.0 else {
            return Timestamp::now();
        };
        let read = steps.reads.fetch_add(1, Ordering::Relaxed);
        Timestamp::from_microsecond(steps.start + read * steps.step).expect("a stepped time is in range")
    }

    pub fn instant(&self) -> Instant {
        let Some(steps) = &self.0 else {
            return Instant::now();
        };
        let read = steps.reads.fetch_add(1, Ordering::Relaxed);
        steps.origin + Duration::from_micros((read * steps.step).unsigned_abs())
    }

    pub fn id(&self) -> Uuid {
        let Some(steps) = &self.0 else {
            return Uuid::new_v4();
        };
        Uuid::from_u128(u128::from(steps.ids.fetch_add(1, Ordering::Relaxed) + 1) << 96)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stepping_source_reads_its_start_then_one_step_later_each_time_and_numbers_its_ids_from_one() {
        let at = |seconds: i64| Timestamp::from_microsecond(1_800_000_000_000_000 + seconds * 1_000_000).unwrap();
        let source = Source::stepping(at(0), Duration::from_secs(1));
        let stamps: Vec<Timestamp> = (0..3).map(|_| source.now()).collect();
        assert_eq!(stamps, [at(0), at(1), at(2)]);
        let instant = source.instant();
        assert_eq!((source.now(), source.instant().duration_since(instant)), (at(4), Duration::from_secs(2)));
        let ids: Vec<String> = (0..3).map(|_| source.id().to_string()).collect();
        assert_eq!(
            ids,
            [
                "00000001-0000-0000-0000-000000000000",
                "00000002-0000-0000-0000-000000000000",
                "00000003-0000-0000-0000-000000000000"
            ]
        );
    }
}
