//! Submission-order selection and attachment of an indexed heap pass.

use std::collections::HashSet;
use std::hash::Hash;

pub(crate) struct Gate(Option<u64>);

impl Gate {
    pub(crate) const fn new() -> Self {
        Self(None)
    }

    pub(crate) fn take(&mut self, frame: u64) -> bool {
        if self.0.is_some_and(|last| frame <= last) {
            return false;
        }
        self.0 = Some(frame);
        true
    }
}

pub(crate) enum StepKind<K> {
    Reset,
    Refresh(K),
    Other,
}

/// Replacements are in recorded order, with indices in the original
/// sequence. Work backwards so every index stays valid. A refresh
/// inserted earlier can make one already recorded redundant: run the
/// per-epoch rule once over the resulting sequence in order.
pub(crate) fn splice<S, K: Eq + Hash, H: std::hash::BuildHasher>(
    steps: &mut Vec<S>,
    replacements: Vec<(usize, Vec<S>)>,
    seen: &mut HashSet<K, H>,
    kind: impl Fn(&S) -> StepKind<K>,
) {
    let mut inserted = false;
    for (at, added) in replacements.into_iter().rev() {
        inserted |= !added.is_empty();
        steps.splice(at..=at, added);
    }
    if !inserted {
        return;
    }
    seen.clear();
    steps.retain(|step| match kind(step) {
        StepKind::Reset => {
            seen.clear();
            true
        }
        StepKind::Refresh(key) => seen.insert(key),
        StepKind::Other => true,
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_submitted_list_wins_the_frame_for_any_heap() {
        let mut gate = Gate::new();
        assert!(gate.take(0));
        assert!(!gate.take(0));
        assert!(gate.take(1));
    }

    #[test]
    fn reset_list_does_not_take_its_frame() {
        let mut gate = Gate::new();
        let mut abandoned = vec![3];
        abandoned.clear();
        for frame in abandoned {
            assert!(gate.take(frame));
        }
        assert!(gate.take(3));
        assert!(!gate.take(3));
    }

    #[test]
    fn overtaken_list_does_not_run_an_old_pass() {
        let mut gate = Gate::new();
        assert!(gate.take(2));
        assert!(!gate.take(1));
        assert!(!gate.take(2));
        assert!(gate.take(3));
    }

    #[test]
    fn splice_preserves_positions_and_refresh_epochs() {
        #[derive(Debug, PartialEq, Eq)]
        enum Step {
            Copy,
            Run,
            Marker,
            Refresh(u8, &'static str),
            Exact(u8),
        }
        use Step::*;
        let mut steps = vec![
            Refresh(0, "before"),
            Copy,
            Refresh(1, "before"),
            Marker,
            Refresh(2, "after"),
            Exact(2),
            Run,
            Refresh(2, "after run"),
            Copy,
            Refresh(2, "after copy"),
        ];
        assert_eq!(steps[3], Marker);
        let mut seen = HashSet::from([(2, false)]);
        splice(
            &mut steps,
            vec![(
                3,
                vec![Refresh(0, "pass"), Refresh(1, "pass"), Refresh(2, "pass")],
            )],
            &mut seen,
            |step| match *step {
                Copy | Run => StepKind::Reset,
                Refresh(key, _) => StepKind::Refresh((key, false)),
                Exact(key) => StepKind::Refresh((key, true)),
                Marker => StepKind::Other,
            },
        );
        assert_eq!(
            steps,
            [
                Refresh(0, "before"),
                Copy,
                Refresh(1, "before"),
                Refresh(0, "pass"),
                Refresh(2, "pass"),
                Exact(2),
                Run,
                Refresh(2, "after run"),
                Copy,
                Refresh(2, "after copy"),
            ]
        );
        assert_eq!(seen, HashSet::from([(2, false)]));
    }

    #[test]
    fn splice_multiple_markers_including_a_skipped_frame() {
        #[derive(Debug, PartialEq, Eq)]
        enum Step {
            Marker,
            Copy,
            Run,
            Refresh(u8),
        }
        use Step::*;
        let mut steps = vec![Marker, Refresh(1), Copy, Marker, Run, Marker, Refresh(1)];
        let mut seen = HashSet::from([1]);
        let mut gate = Gate::new();
        let replacements = [
            (0, 3, vec![Refresh(1), Refresh(2)]),
            (3, 4, vec![Refresh(1)]),
            (5, 3, vec![Refresh(2)]),
        ]
        .into_iter()
        .map(|(at, frame, refreshes)| {
            (
                at,
                if gate.take(frame) {
                    refreshes
                } else {
                    Vec::new()
                },
            )
        })
        .collect();
        splice(&mut steps, replacements, &mut seen, |step| match *step {
            Copy | Run => StepKind::Reset,
            Refresh(key) => StepKind::Refresh(key),
            Marker => panic!("marker was not replaced"),
        });
        assert_eq!(
            steps,
            [Refresh(1), Refresh(2), Copy, Refresh(1), Run, Refresh(1)]
        );
        assert_eq!(seen, HashSet::from([1]));
    }
}
