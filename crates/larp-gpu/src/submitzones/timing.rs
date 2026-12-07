use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

const SLOW: Duration = Duration::from_millis(100);

#[derive(Clone, Copy)]
pub(crate) struct CapFlight {
    pub(crate) number: u64,
    pub(crate) queue: usize,
    pub(crate) fence: u64,
    pub(crate) sent: Instant,
}

pub(crate) struct CapTimeline {
    pub(crate) flight: CapFlight,
    pub(crate) completed_at_start: u64,
    pub(crate) observed: Option<Instant>,
    pub(crate) landed: Option<Instant>,
}

pub(crate) struct CapReport {
    pub(crate) began: Instant,
    pub(crate) ended: Instant,
    pub(crate) phases: [Duration; 6],
    pub(crate) oldest: Option<CapTimeline>,
    pub(crate) worker_depth: Option<usize>,
}

/// Time the relay spent in each phase while the submission worker waited
/// for room at the list cap. A phase can have begun before the waiter got
/// there: count only the overlap, not the rest of that flight's time.
pub(crate) struct CapWait {
    began: Instant,
    fences: [Duration; 2],
    landing: Duration,
    fetch: Duration,
    oldest: Option<CapTimeline>,
    worker_depth: Option<usize>,
}

impl CapWait {
    pub(crate) fn new(began: Instant) -> Self {
        Self {
            began, fences: [Duration::ZERO; 2], landing: Duration::ZERO, fetch: Duration::ZERO,
            oldest: None, worker_depth: None,
        }
    }

    pub(crate) fn watch(
        &mut self, oldest: Option<(CapFlight, u64, Option<Instant>)>, worker_depth: Option<usize>,
    ) {
        self.oldest = oldest.map(|(flight, completed_at_start, observed)| CapTimeline {
            flight,
            completed_at_start,
            observed,
            landed: None,
        });
        self.worker_depth = worker_depth;
    }

    pub(crate) fn observed(&mut self, number: u64, at: Instant) {
        if let Some(oldest) = &mut self.oldest
            && oldest.flight.number == number
        {
            oldest.observed.get_or_insert(at);
        }
    }

    pub(crate) fn fence(&mut self, queue: usize, began: Instant, ended: Instant) {
        self.fences[queue] += ended.saturating_duration_since(began.max(self.began));
    }

    pub(crate) fn landed(&mut self, number: Option<u64>, began: Instant, ended: Instant, fetch: Option<(Instant, Instant)>) {
        self.landing += ended.saturating_duration_since(began.max(self.began));
        if let Some((began, ended)) = fetch {
            self.fetch += ended.saturating_duration_since(began.max(self.began));
        }
        if let Some(oldest) = &mut self.oldest
            && number == Some(oldest.flight.number)
        {
            oldest.landed = Some(ended);
        }
    }

    pub(crate) fn slow(self, ended: Instant) -> Option<CapReport> {
        let total = ended.duration_since(self.began);
        if total < SLOW {
            return None;
        }
        let [graphics, compute] = self.fences;
        let other_landing = self.landing.saturating_sub(self.fetch);
        let outside = total.saturating_sub(graphics + compute + self.landing);
        // Total, host queue fence waits, fallback fetch, other landing, outside.
        Some(CapReport {
            began: self.began,
            ended,
            phases: [total, graphics, compute, self.fetch, other_landing, outside],
            oldest: self.oldest,
            worker_depth: self.worker_depth,
        })
    }
}

/// A thread charges only the innermost entry. When it ends, the entry
/// below it resumes from that moment, not from when it was first entered.
/// Keep the original outer bucket and start apart from the stack: a
/// stage can replace the top even when there is nothing below it.
pub(super) struct Timing<const N: usize> {
    stack: Vec<(usize, Instant)>,
    outer: Option<(usize, Instant)>,
    buckets: [Duration; N],
}

pub(super) struct SlowCall<const N: usize> {
    pub(super) outer: usize,
    pub(super) total: Duration,
    buckets: [Duration; N],
}

impl<const N: usize> SlowCall<N> {
    pub(super) fn longest(&self) -> impl Iterator<Item = (usize, Duration)> + '_ {
        let mut order: [usize; N] = std::array::from_fn(|i| i);
        order.sort_unstable_by_key(|&i| (std::cmp::Reverse(self.buckets[i]), i));
        order.into_iter().take(5).map(|i| (i, self.buckets[i])).filter(|&(_, time)| !time.is_zero())
    }
}

impl<const N: usize> Timing<N> {
    pub(super) const fn new() -> Self {
        Self { stack: Vec::new(), outer: None, buckets: [Duration::ZERO; N] }
    }

    fn charge(&mut self, now: Instant) {
        if let Some(&(bucket, began)) = self.stack.last() {
            self.buckets[bucket] += now - began;
        }
    }

    pub(super) fn push(&mut self, bucket: usize, reportable: bool, now: Instant) {
        if self.stack.is_empty() {
            self.buckets.fill(Duration::ZERO);
            self.outer = reportable.then_some((bucket, now));
        } else {
            self.charge(now);
        }
        self.stack.push((bucket, now));
    }

    pub(super) fn replace(&mut self, bucket: usize, now: Instant) {
        self.charge(now);
        if let Some(top) = self.stack.last_mut() {
            *top = (bucket, now);
        }
    }

    pub(super) fn pop(&mut self, now: Instant) -> Option<SlowCall<N>> {
        self.charge(now);
        self.stack.pop();
        if let Some((_, resumed)) = self.stack.last_mut() {
            *resumed = now;
            return None;
        }
        let (outer, began) = self.outer.take()?;
        let total = now - began;
        if total < SLOW {
            return None;
        }
        Some(SlowCall { outer, total, buckets: self.buckets })
    }
}

const PRINTING: u64 = u64::MAX;

/// Only a slow call touches these. One thread owns the line until it has
/// written it, and the next second is measured from then, not from when
/// that thread was picked. Suppressed calls share one word so taking
/// their count takes exactly the maximum for those same calls.
pub(super) struct Reports {
    epoch: OnceLock<Instant>,
    next_ms: AtomicU64,
    skipped: AtomicU64,
}

impl Reports {
    pub(super) const fn new() -> Self {
        Self { epoch: OnceLock::new(), next_ms: AtomicU64::new(0), skipped: AtomicU64::new(0) }
    }

    fn claim(&self, now_ms: u64) -> bool {
        let next = self.next_ms.load(Relaxed);
        now_ms >= next && self.next_ms.compare_exchange(next, PRINTING, Relaxed, Relaxed).is_ok()
    }

    pub(super) fn start(&self, total: Duration) -> Option<Line<'_>> {
        let now_ms = self.epoch.get().map_or(0, |epoch| epoch.elapsed().as_millis() as u64);
        if self.claim(now_ms) {
            // Only the owner of the first line can initialize the clock.
            let epoch = self.epoch.get_or_init(Instant::now);
            Some(Line { reports: self, epoch })
        } else {
            self.skip(total);
            None
        }
    }

    fn skip(&self, total: Duration) {
        let ms = total.as_millis().min(u32::MAX.into()) as u32;
        let _ = self.skipped.fetch_update(Relaxed, Relaxed, |skipped| {
            let (count, longest) = unpack(skipped);
            Some((u64::from(count.saturating_add(1)) << 32) | u64::from(longest.max(ms)))
        });
    }
}

fn unpack(skipped: u64) -> (u32, u32) {
    ((skipped >> 32) as u32, skipped as u32)
}

pub(super) struct Line<'a> {
    reports: &'a Reports,
    epoch: &'a Instant,
}

impl Line<'_> {
    pub(super) fn take_skipped(&self) -> (u32, u32) {
        unpack(self.reports.skipped.swap(0, Relaxed))
    }
}

impl Drop for Line<'_> {
    fn drop(&mut self) {
        // Round up so truncating the clock cannot let the next line out early.
        let ms = self.epoch.elapsed().as_nanos().div_ceil(1_000_000) as u64;
        self.reports.next_ms.store(ms + 1000, Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slow_cap_wait_counts_only_its_overlap_with_the_relay() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut cap = CapWait::new(at(25));
        cap.fence(0, at(0), at(65));
        cap.fence(1, at(70), at(100));
        cap.landed(None, at(105), at(165), Some((at(115), at(155))));
        assert_eq!(cap.slow(at(170)).unwrap().phases.map(|d| d.as_millis()), [145, 40, 30, 40, 20, 15]);

        let mut cap = CapWait::new(at(25));
        cap.landed(None, at(5), at(110), Some((at(15), at(55))));
        assert_eq!(cap.slow(at(125)).unwrap().phases.map(|d| d.as_millis()), [100, 0, 0, 30, 55, 15]);
        assert!(CapWait::new(at(25)).slow(at(124)).is_none());
    }

    #[test]
    fn cap_timeline_keeps_the_oldest_flight_and_its_first_observation() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let flight = CapFlight { number: 10, queue: 0, fence: 42, sent: at(5) };
        let mut cap = CapWait::new(at(10));
        cap.watch(Some((flight, 41, None)), Some(3));
        cap.observed(11, at(30));
        cap.observed(10, at(75));
        cap.observed(10, at(80));
        cap.landed(Some(10), at(75), at(90), None);
        cap.landed(Some(11), at(95), at(105), None);
        let report = cap.slow(at(110)).unwrap();
        assert_eq!(report.worker_depth, Some(3));
        let oldest = report.oldest.unwrap();
        assert_eq!(oldest.flight.sent, at(5));
        assert_eq!(oldest.completed_at_start, 41);
        assert_eq!(oldest.observed, Some(at(75)));
        assert_eq!(oldest.landed, Some(at(90)));

        let mut cap = CapWait::new(at(10));
        cap.watch(Some((flight, 42, Some(at(8)))), None);
        assert_eq!(cap.slow(at(110)).unwrap().oldest.unwrap().observed, Some(at(8)));
        let mut cap = CapWait::new(at(10));
        cap.watch(Some((flight, 42, Some(at(10)))), None);
        cap.observed(10, at(15));
        assert_eq!(cap.slow(at(110)).unwrap().oldest.unwrap().observed, Some(at(10)));
    }

    #[test]
    fn outer_call_keeps_its_name_and_only_the_active_bucket_gets_time() {
        let mut timing = Timing::<6>::new();
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        timing.push(0, true, start);
        timing.replace(1, at(10));
        timing.push(2, false, at(20));
        timing.push(3, false, at(30));
        assert!(timing.pop(at(75)).is_none());
        timing.replace(4, at(80));
        assert!(timing.pop(at(90)).is_none());
        timing.push(5, true, at(92));
        assert!(timing.pop(at(97)).is_none());
        let call = timing.pop(at(100)).unwrap();
        assert_eq!((call.outer, call.total), (0, Duration::from_millis(100)));
        assert_eq!(call.buckets.map(|time| time.as_millis()), [10, 15, 15, 45, 10, 5]);
        assert_eq!(call.longest().map(|(bucket, _)| bucket).collect::<Vec<_>>(), [3, 1, 2, 0, 4]);
    }

    #[test]
    fn only_slow_recognized_outer_calls_are_reported() {
        let mut timing = Timing::<2>::new();
        let start = Instant::now();
        timing.push(0, true, start);
        assert!(timing.pop(start + Duration::from_millis(99)).is_none());
        timing.push(1, true, start);
        let call = timing.pop(start + SLOW).unwrap();
        assert_eq!(call.longest().collect::<Vec<_>>(), [(1, SLOW)]);
        timing.push(0, false, start);
        timing.push(1, true, start);
        assert!(timing.pop(start + SLOW).is_none());
        assert!(timing.pop(start + SLOW).is_none());
    }

    #[test]
    fn one_line_owns_the_rate_limit_and_pairs_the_skipped_count_and_longest() {
        let reports = Reports::new();
        let line = reports.start(SLOW).unwrap();
        std::thread::scope(|scope| {
            for ms in [107, 410, 123] {
                let reports = &reports;
                scope.spawn(move || assert!(reports.start(Duration::from_millis(ms)).is_none()));
            }
        });
        assert_eq!(line.take_skipped(), (3, 410));
        assert_eq!(line.take_skipped(), (0, 0));
        drop(line);
        let next = reports.next_ms.load(Relaxed);
        assert!(!reports.claim(next - 1));
        assert!(reports.claim(next));
    }
}
