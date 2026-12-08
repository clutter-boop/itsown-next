use std::collections::VecDeque;

/// Frames the submit thread must have begun since a free before its stamp
/// is taken (see the parent module).
pub(super) const FRAMES: u64 = 3;

/// Slots waiting at most. The pool holds 327,680; a driven run frees up to
/// some 2,800 a frame.
pub(super) const LIMIT: usize = 65_536;

struct Waiting {
    slot: u64,
    kept_buffer: bool,
    frame: u64,
    /// The last submission started when the wait reached FRAMES; 0 until then.
    stamp: u64,
}

pub(super) struct Queue {
    waiting: VecDeque<Waiting>,
    /// The length of the stamped prefix. Its slots keep their original
    /// fence stamps until they leave, so there is no need to walk past them
    /// each time another slot is freed while the GPU is still behind.
    stamped: usize,
}

impl Queue {
    pub(super) const fn new() -> Self {
        Self { waiting: VecDeque::new(), stamped: 0 }
    }

    pub(super) fn len(&self) -> usize {
        self.waiting.len()
    }

    pub(super) fn push(&mut self, slot: u64, kept_buffer: bool, frame: u64) {
        self.waiting.push_back(Waiting { slot, kept_buffer, frame, stamp: 0 });
    }

    /// The same FIFO walk either way: stamp through the first ineligible
    /// slot, then return from the front only after its stamp has finished
    /// or the pool limit forces it out. Skipping the already stamped prefix
    /// changes neither step, even if two frees sampled frames out of order.
    pub(super) fn take_ready(&mut self, frame: u64, started: u64, finished: u64, cursor: bool) -> (Vec<(u64, bool)>, u64, u64) {
        let from = if cursor { self.stamped } else { 0 };
        for w in self.waiting.range_mut(from..) {
            if w.stamp != 0 {
                continue;
            }
            if frame < w.frame + FRAMES {
                break;
            }
            w.stamp = started.max(1);
            self.stamped += 1;
        }
        let mut ready = Vec::new();
        let (mut early, mut waited_frames) = (0, 0);
        while let Some(w) = self.waiting.front() {
            let unfinished = w.stamp == 0 || finished < w.stamp;
            let over = self.len() > LIMIT;
            if !over && unfinished {
                break;
            }
            early += u64::from(over && unfinished);
            waited_frames += frame.saturating_sub(w.frame);
            self.stamped -= usize::from(w.stamp != 0);
            ready.push((w.slot, w.kept_buffer));
            self.waiting.pop_front();
        }
        (ready, early, waited_frames)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursor_matches_full_scan_during_backlog_and_ring_wrap() {
        let mut full = Queue::new();
        let mut fast = Queue::new();
        for frame in 0_u64..100 {
            for i in 0..17 {
                let slot = frame * 17 + i;
                let freed = if i % 7 == 0 { frame.saturating_sub(1) } else { frame };
                for q in [&mut full, &mut fast] {
                    q.push(slot, i % 2 == 0, freed);
                }
                let finished = frame.saturating_sub(7);
                assert_eq!(fast.take_ready(frame, frame, finished, true),
                           full.take_ready(frame, frame, finished, false));
                assert_eq!(fast.stamped,
                           fast.waiting.iter().take_while(|w| w.stamp != 0).count());
            }
        }
        let drained = fast.take_ready(105, 100, 100, true);
        assert_eq!(drained, full.take_ready(105, 100, 100, false));
        let (ready, early, _) = drained;
        assert_eq!(early, 0);
        assert_eq!(ready.last(), Some(&(1699, true)));
        assert_eq!((fast.len(), fast.stamped), (0, 0));
    }

    #[test]
    fn cursor_keeps_the_original_stamp_and_buffer_flag_through_early_returns() {
        let mut q = Queue::new();
        q.push(0, true, 1);
        assert!(q.take_ready(4, 0, 0, true).0.is_empty());
        for i in 1..=LIMIT as u64 {
            q.push(i, false, 4);
        }
        assert_eq!(q.take_ready(4, 12, 0, true), (vec![(0, true)], 1, 3));
        assert_eq!(q.stamped, 0);
        q.push(LIMIT as u64 + 1, true, 4);
        assert_eq!(q.take_ready(4, 13, 0, true), (vec![(1, false)], 1, 0));
        assert_eq!(q.stamped, 0);
        assert!(q.take_ready(7, 15, 14, true).0.is_empty());
        let (ready, early, waited) = q.take_ready(8, 16, 15, true);
        assert_eq!(ready.len(), LIMIT);
        assert_eq!(ready[0], (2, false));
        assert_eq!(ready[LIMIT - 1], (LIMIT as u64 + 1, true));
        assert_eq!((early, waited, q.stamped), (0, LIMIT as u64 * 4, 0));
    }
}
