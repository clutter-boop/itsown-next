/// The fed heap has only one copy, even through its alternate element grids.
/// A direct CPU write must not reach either an unfinished submission or a
/// range a pending staged update will later overwrite with older bytes.
pub(crate) fn may_write(last_submission: u64, finished: u64, staged: bool) -> bool {
    finished >= last_submission && !staged
}

#[cfg(test)]
mod tests {
    use super::may_write;

    #[test]
    fn direct_writes_resume_only_after_the_submission_and_its_copies() {
        assert!(may_write(0, 0, false));
        assert!(!may_write(6, 5, false));
        assert!(!may_write(6, 5, true));
        assert!(!may_write(6, 6, true));
        assert!(may_write(6, 6, false));
    }
}
