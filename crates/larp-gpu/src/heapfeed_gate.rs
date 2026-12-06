use std::ffi::OsStr;

pub(crate) fn upload_enabled(value: Option<&OsStr>) -> bool {
    value != Some(OsStr::new("0"))
}

/// The fed heap has only one copy, even through its alternate element grids.
/// A direct CPU write must not reach either an unfinished submission or a
/// range a pending staged update will later overwrite with older bytes.
pub(crate) struct Gate {
    last_submission: u64,
}

impl Gate {
    pub(crate) const fn new() -> Self {
        Self { last_submission: 0 }
    }

    pub(crate) fn begin_submission(&mut self, number: u64) {
        self.last_submission = number;
    }

    pub(crate) fn may_write(&self, finished: u64, staged: bool) -> bool {
        finished >= self.last_submission && !staged
    }
}

#[cfg(test)]
mod tests {
    use super::{Gate, upload_enabled};
    use std::ffi::OsStr;

    #[test]
    fn only_zero_disables_upload() {
        assert!(upload_enabled(None));
        for value in ["", "1", "false", "00"] {
            assert!(upload_enabled(Some(OsStr::new(value))));
        }
        assert!(!upload_enabled(Some(OsStr::new("0"))));
    }

    #[test]
    fn direct_writes_resume_only_after_the_submission_and_its_copies() {
        let mut gate = Gate::new();
        assert!(gate.may_write(0, false));
        gate.begin_submission(6);
        assert!(!gate.may_write(5, false));
        assert!(!gate.may_write(5, true));
        assert!(!gate.may_write(6, true));
        assert!(gate.may_write(6, false));
    }

    #[test]
    fn submission_started_before_the_first_fill_still_blocks_direct_writes() {
        let mut gate = Gate::new();
        gate.begin_submission(6);
        gate.begin_submission(7);
        // The first fill publishes the heap; an announcement is staged
        // while 6 is still in flight, and 7 drains the staged queue.
        assert!(!gate.may_write(5, true));
        assert!(!gate.may_write(6, false));
        assert!(gate.may_write(7, false));
    }
}
