use std::ffi::OsStr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

pub(super) fn enabled(switch: Option<&OsStr>) -> bool {
    switch != Some(OsStr::new("0"))
}

/// A resident object and when it was last used. A recording's reference
/// takes it out of consideration even if the idle interval has elapsed.
pub(super) struct Resident<T> {
    pub(super) value: T,
    used: AtomicU64,
}

impl<T> Resident<T> {
    pub(super) fn new(value: T, now: u64) -> Arc<Self> {
        Arc::new(Self {
            value,
            used: AtomicU64::new(now),
        })
    }

    pub(super) fn used(&self, now: u64) {
        self.used.fetch_max(now, Relaxed);
    }

    pub(super) fn can_evict(this: &mut Arc<Self>, now: u64, idle: u64) -> bool {
        Arc::get_mut(this).is_some_and(|p| now.saturating_sub(*p.used.get_mut()) >= idle)
    }

    /// A failed recreation leaves the slot empty, so the next binding can
    /// try again after a transient driver failure.
    pub(super) fn get_or_rebuild(
        slot: &mut Option<Arc<Self>>,
        rebuild: impl FnOnce() -> Option<Arc<Self>>,
    ) -> Option<&Arc<Self>> {
        if slot.is_none() {
            *slot = Some(rebuild()?);
        }
        slot.as_ref()
    }
}

#[cfg(test)]
mod tests {
    use super::{OsStr, Resident, enabled};

    #[test]
    fn only_zero_turns_eviction_off() {
        assert!(enabled(None));
        assert!(!enabled(Some(OsStr::new("0"))));
        for value in ["1", "", "false", "0 "] {
            assert!(enabled(Some(OsStr::new(value))));
        }
    }

    #[test]
    fn the_idle_interval_must_have_elapsed() {
        let mut object = Resident::new((), 10_000);
        assert_eq!(object.value, ());
        assert!(!Resident::can_evict(&mut object, 69_999, 60_000));
        assert!(Resident::can_evict(&mut object, 70_000, 60_000));
        assert!(!Resident::can_evict(&mut object, 9_999, 60_000));
    }

    #[test]
    fn held_objects_cannot_be_evicted_and_their_last_use_moves_forward() {
        let mut object = Resident::new((), 0);
        let list = object.clone();
        assert!(!Resident::can_evict(&mut object, 100_000, 60_000));
        let other_list = object.clone();
        list.used(100_000);
        other_list.used(99_999);
        drop(list);
        assert!(!Resident::can_evict(&mut object, 160_000, 60_000));
        drop(other_list);
        assert!(!Resident::can_evict(&mut object, 159_999, 60_000));
        assert!(Resident::can_evict(&mut object, 160_000, 60_000));
    }

    #[test]
    fn a_failed_rebuild_can_be_retried() {
        let mut slot = None;
        assert!(Resident::get_or_rebuild(&mut slot, || None).is_none());
        let resident =
            Resident::get_or_rebuild(&mut slot, || Some(Resident::new(17, 100))).unwrap();
        assert_eq!(resident.value, 17);
        assert!(Resident::get_or_rebuild(&mut slot, || panic!("already resident")).is_some());
    }
}
