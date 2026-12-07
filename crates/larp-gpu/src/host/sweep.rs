/// Minimum interval before sweeping while submissions remain in flight.
pub(crate) const SWEEP_SETTLE_MS: u64 = 5000;

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Sweep {
    Skip,
    Idle,
    InFlight,
    Settle,
}

pub(crate) fn next(flying: bool, elapsed_ms: u64, nonblocking: bool) -> Sweep {
    if !flying {
        Sweep::Idle
    } else if elapsed_ms <= SWEEP_SETTLE_MS {
        Sweep::Skip
    } else if nonblocking {
        Sweep::InFlight
    } else {
        Sweep::Settle
    }
}

#[cfg(test)]
mod tests {
    use super::{SWEEP_SETTLE_MS, Sweep, next};

    #[test]
    fn sweeps_in_flight_on_the_same_schedule_without_settling() {
        assert_eq!(next(true, SWEEP_SETTLE_MS, true), Sweep::Skip);
        assert_eq!(next(true, SWEEP_SETTLE_MS + 1, true), Sweep::InFlight);
    }

    #[test]
    fn switch_off_restores_the_legacy_settle() {
        assert_eq!(next(true, SWEEP_SETTLE_MS, false), Sweep::Skip);
        assert_eq!(next(true, SWEEP_SETTLE_MS + 1, false), Sweep::Settle);
    }

    #[test]
    fn idle_sweeps_run_in_either_mode() {
        assert_eq!(next(false, 0, true), Sweep::Idle);
        assert_eq!(next(false, 0, false), Sweep::Idle);
    }
}
