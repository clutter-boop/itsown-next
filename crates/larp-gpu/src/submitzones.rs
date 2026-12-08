//! The submit path's zones in the profiler and in the slow-call report:
//! the title's queue calls and present, the frame event wait, the layer's
//! places around a submission ([`enter`]), the stages of a submission
//! one after another inside it
//! ([`submission`], [`to`]), and the waits and host calls inside those
//! ([`within`], [`host`]).
//!
//! A place entered is a zone until its guard goes; a stage is a zone from
//! its [`to`] until the next one or the end of the place it is in. A place
//! entered inside a stage is a zone inside the stage's, its own stages end
//! with it, and the stage goes on after it. The report uses the same
//! nesting, charging only the innermost zone and keeping the outer
//! call's name even when it changes stages. It does not need the profiler.
//! A reader of the trace finds the frames by "the title's present".

use std::cell::RefCell;
use std::fmt::Write;
use std::sync::OnceLock;
use std::time::Instant;
use larp_tracy::Zone;

mod timing;
pub(crate) use timing::{CapFlight, CapReport, CapWait};
use timing::{Reports, SlowCall, Timing};

static CAP_EPOCH: OnceLock<Instant> = OnceLock::new();

pub(crate) fn flight_send_time() -> Instant {
    let now = Instant::now();
    CAP_EPOCH.get_or_init(|| now);
    now
}

pub(crate) fn report_cap_wait(report: CapReport, next_send: Instant) {
    static REPORTS: Reports = Reports::new();
    let [total, graphics, compute, fetch, landing, outside] = report.phases;
    let Some(line) = REPORTS.start(total) else { return };
    let (skipped, longest_skipped) = line.take_skipped();
    let epoch = *CAP_EPOCH.get().expect("a wait at the list cap follows a send");
    let us = |at: Instant| at.duration_since(epoch).as_micros();
    let oldest = report.oldest.as_ref();
    tracing::info!(
        target: "larp_gpu::host",
        "the relay at the in-flight list cap: {} ms; waiting on flight fences: graphics {} ms, compute {} ms; \
         waiting on a fallback fetch fence {} ms; other landing work {} ms; outside those phases {} ms; \
         oldest_submission={:?} queue={:?} fence_target={:?} fence_completed_at_start={:?} \
         flight_sent_us={:?} fence_observed_us={:?} relay_landed_us={:?} wait_start_us={} wait_end_us={} \
         worker_queue_depth={:?} next_send_us={} after_wait_to_next_send_us={}; \
         {skipped} more slow cap waits since the last line, the longest {longest_skipped} ms",
        total.as_millis(), graphics.as_millis(), compute.as_millis(), fetch.as_millis(), landing.as_millis(), outside.as_millis(),
        oldest.map(|o| o.flight.number), oldest.map(|o| o.flight.queue), oldest.map(|o| o.flight.fence),
        oldest.map(|o| o.completed_at_start), oldest.map(|o| us(o.flight.sent)),
        oldest.and_then(|o| o.observed).map(us), oldest.and_then(|o| o.landed).map(us),
        us(report.began), us(report.ended), report.worker_depth, us(next_send),
        next_send.saturating_duration_since(report.ended).as_micros(),
    );
}

/// A place or stage that has a zone.
#[derive(Clone, Copy)]
pub(crate) enum Place {
    // `Host::submit`, stage by stage.
    /// Waiting for the submission lock.
    Lock,
    /// `plan_card_order`.
    Plan,
    /// `late_blocked` and the settle or wait it asks for.
    Blocked,
    /// The sweep, with the settle made for it.
    Sweep,
    /// `make_waiting`, `shadow::preparing`.
    Begin,
    /// The one write-watch asking, its rechecks and the settles they ask for.
    AskOnce,
    /// `run_deferred` of each list (with its planned fills' wait).
    Steps,
    /// `prelude` of each list.
    Preludes,
    /// `Batch::flush`.
    Flush,
    /// `ask_once_end`, `take_snapshots`, the settle for card results.
    Snapshots,
    PiecesSend,
    TextureSend,
    SmallSend,
    CardBefore,
    /// The host's `ExecuteCommandLists` of the lists, its `Signal`, the
    /// card clock's signal.
    Execute,
    /// After the send: the ranges the flight declares, until the return.
    After,
    /// A submission that is waited for: from its execute to the return.
    Sync,
    // Outside `Host::submit`.
    /// The title's `ExecuteCommandLists`, outside what is below.
    Queue,
    /// `execute_late` around its submission: joining the line of flights.
    Join,
    /// `execute_late` after the join: the settle or wait it asks for
    /// (fewer than 256 lists in the air; bottom-of-pipe writes).
    Most,
    /// `land`: landed flights' lists reset and kept.
    Land,
    /// `queue::release_held`, outside the submissions it makes.
    Release,
    /// The title's present, outside the above.
    Present,
    /// The title's queue `Signal`.
    Signal,
    /// The title's queue `Wait`.
    Wait,
    /// The frame event wait (`frame::wait`, sleeping to the tick).
    FrameWait,
}

/// A wait or host call inside a place ([`within`]).
#[derive(Clone, Copy)]
pub(crate) enum Kind {
    /// Waiting for a host fence directly, not for the relay to land a flight.
    CardFence,
    /// A host call of the layer's own: list resets and closes,
    /// `ExecuteCommandLists`, `UpdateTileMappings`, signals.
    Host,
    RelaySync,
    RelayValue,
    RelayRefresh,
    RelayRead,
    RelayRun,
    RelayListCap,
    RelayResults,
    RelayFence,
    SubmitDrain,
    FrameGeneration,
    SwapPresent,
    PresentReport,
    /// Waiting for the submission lock outside a submission.
    Lock,
}

impl Kind {
    fn bucket(self) -> usize {
        match self {
            Self::Lock => Place::Lock as usize,
            _ => PLACES + self as usize,
        }
    }
}

const PLACES: usize = Place::FrameWait as usize + 1;
const BUCKETS: usize = PLACES + Kind::Lock as usize;
const NAMES: [&str; BUCKETS] = [
    "waiting for the submission lock",
    "planning the card's order",
    "checking for blocked flights",
    "sweep",
    "preparing the submission",
    "the write-watch asking",
    "steps",
    "preludes",
    "flushes",
    "snapshots",
    "sending copy pieces",
    "sending textures",
    "sending small copies",
    "marking the card's time before the send",
    "execute and signal",
    "after the send",
    "finishing a waited-for submission",
    "the title's ExecuteCommandLists",
    "joining the line of flights",
    "keeping fewer than 256 lists in the air",
    "resetting landed lists",
    "release_held",
    "the title's present",
    "the title's queue Signal",
    "the title's queue Wait",
    "frame event wait",
    "waiting for a host card fence",
    "host calls",
    "landing flights for synchronous work",
    "landing flights for a title memory wait",
    "landing flights before refreshing title memory",
    "landing flights that write bytes needed on the CPU",
    "landing flights before a deferred callback",
    "landing flights at the in-flight list cap",
    "landing flights to free card result slots",
    "landing flights for a title fence",
    "draining the submission worker",
    "preparing frame generation",
    "swap chain Present (including any Streamline hook)",
    "reporting frame statistics",
];

thread_local! {
    /// The zone of the stage this thread is in.
    static STAGE: RefCell<Option<Zone>> = const { RefCell::new(None) };
    static TIMING: RefCell<Timing<BUCKETS>> = const { RefCell::new(Timing::new()) };
}

fn push(bucket: usize, reportable: bool) {
    TIMING.with_borrow_mut(|timing| timing.push(bucket, reportable, Instant::now()));
}

fn pop() {
    if let Some(call) = TIMING.with_borrow_mut(|timing| timing.pop(Instant::now())) {
        report(call);
    }
}

/// Only the thread writing the line looks up the PC's memory. Neither
/// the clock nor the skipped-call counters are shared by ordinary calls.
#[cold]
fn report(call: SlowCall<BUCKETS>) {
    static REPORTS: Reports = Reports::new();
    if !tracing::enabled!(tracing::Level::INFO) {
        return;
    }
    let Some(line) = REPORTS.start(call.total) else {
        return;
    };
    let outer = if call.outer == Place::Join as usize {
        "execute_late on the submission thread"
    } else {
        NAMES[call.outer]
    };
    let mut buckets = String::new();
    for (bucket, time) in call.longest() {
        if !buckets.is_empty() {
            buckets.push_str(", ");
        }
        let _ = write!(buckets, "{} {} ms", NAMES[bucket], time.as_millis());
    }
    let pc = crate::host::pc_memory().map_or_else(|| "not known".to_owned(), |pc| {
        let mb = |bytes: u64| bytes >> 20;
        format!("{} MB free, {} MB committed of a limit of {} MB", mb(pc.free), mb(pc.committed), mb(pc.commit_limit))
    });
    let (more, longest) = line.take_skipped();
    tracing::info!(
        "submissions: a slow call: {outer} {} ms: {buckets}; the PC: {pc}; {more} more slow calls since the last line, the longest {longest} ms",
        call.total.as_millis()
    );
}

fn of(place: Place) -> Zone {
    use larp_tracy::location as at;
    if !larp_tracy::connected() {
        return Zone::off();
    }
    Zone::at(match place {
        Place::Lock => at!("submit: the submission lock"),
        Place::Plan => at!("submit: plan_card_order"),
        Place::Blocked => at!("submit: late_blocked"),
        Place::Sweep => at!("submit: sweep"),
        Place::Begin => at!("submit: make_waiting"),
        Place::AskOnce => at!("submit: the write-watch asking"),
        Place::Steps => at!("submit: steps (copies, refreshes, fills)"),
        Place::Preludes => at!("submit: preludes"),
        Place::Flush => at!("submit: flushes"),
        Place::Snapshots => at!("submit: snapshots"),
        Place::PiecesSend => at!("submit: pieces_send"),
        Place::TextureSend => at!("submit: texture_send"),
        Place::SmallSend => at!("submit: small_send"),
        Place::CardBefore => at!("submit: card_before"),
        Place::Execute => at!("submit: execute and signal"),
        Place::After => at!("submit: after the send"),
        Place::Sync => at!("submit: waited-for submission"),
        Place::Queue => at!("the title's ExecuteCommandLists"),
        Place::Join => at!("execute_late: join the line"),
        Place::Most => at!("execute_late: the wait under 256 lists"),
        Place::Land => at!("land: lists reset"),
        Place::Release => at!("release_held"),
        Place::Present => at!("the title's present"),
        Place::Signal => at!("the title's queue Signal"),
        Place::Wait => at!("the title's queue Wait"),
        Place::FrameWait => at!("frame event wait"),
    })
}

/// A place's zone and the stage it interrupts, until the guard goes.
#[must_use]
pub(crate) struct Opened {
    zone: Option<Zone>,
    outer: Option<Zone>,
}

/// In `place` until the guard goes.
pub(crate) fn enter(place: Place) -> Opened {
    let reportable = matches!(place, Place::Queue | Place::Present | Place::Release)
        || (matches!(place, Place::Join) && crate::submitter::here());
    push(place as usize, reportable);
    if !larp_tracy::ON {
        return Opened { zone: None, outer: None };
    }
    let zone = of(place);
    let outer = STAGE.with(|s| s.take());
    Opened { zone: Some(zone), outer }
}

/// `Host::submit` until the guard goes: its first stage is the lock.
pub(crate) fn submission() -> Opened {
    push(Place::Lock as usize, false);
    if !larp_tracy::ON {
        return Opened { zone: None, outer: None };
    }
    let zone = larp_tracy::zone!("submission");
    let outer = STAGE.with(|s| s.replace(Some(of(Place::Lock))));
    Opened { zone: Some(zone), outer }
}

impl Drop for Opened {
    fn drop(&mut self) {
        if larp_tracy::ON {
            // Its last stage, then itself, then the stage it interrupted
            // goes on.
            drop(STAGE.with(|s| s.take()));
            drop(self.zone.take());
            let outer = self.outer.take();
            STAGE.with(|s| *s.borrow_mut() = outer);
        }
        pop();
    }
}

/// The next stage of a submission (or the next part of a place).
pub(crate) fn to(place: Place) {
    TIMING.with_borrow_mut(|timing| timing.replace(place as usize, Instant::now()));
    if !larp_tracy::ON {
        return;
    }
    drop(STAGE.with(|s| s.take()));
    let next = of(place);
    STAGE.with(|s| *s.borrow_mut() = Some(next));
}

/// A wait or host call within a place, until the guard goes.
#[must_use]
pub(crate) struct Within {
    _zone: Zone,
}

impl Drop for Within {
    fn drop(&mut self) {
        pop();
    }
}

pub(crate) fn within(kind: Kind) -> Within {
    push(kind.bucket(), false);
    Within { _zone: wait_zone(kind) }
}

fn wait_zone(kind: Kind) -> Zone {
    use larp_tracy::location as at;
    if !larp_tracy::connected() {
        return Zone::off();
    }
    Zone::at(match kind {
        Kind::CardFence => at!("wait: the card"),
        Kind::RelaySync | Kind::RelayValue | Kind::RelayRefresh | Kind::RelayRead | Kind::RelayRun
        | Kind::RelayListCap | Kind::RelayResults | Kind::RelayFence => at!("wait: landings"),
        Kind::Lock => at!("wait: the submission lock"),
        Kind::Host => at!("host call"),
        Kind::PresentReport => at!("present: report frame statistics"),
        // These already have zones where they run.
        Kind::SubmitDrain | Kind::FrameGeneration | Kind::SwapPresent => return Zone::off(),
    })
}

/// `f`, a host call of the layer's own ([`Kind::Host`]).
pub(crate) fn host<R>(f: impl FnOnce() -> R) -> R {
    let _host = within(Kind::Host);
    f()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn slow_present_keeps_worker_drain_generation_and_swap_present_separate() {
        let mut timing = Timing::<BUCKETS>::new();
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        timing.push(Place::Present as usize, true, at(0));
        timing.push(Kind::SubmitDrain.bucket(), false, at(0));
        assert!(timing.pop(at(100)).is_none());
        timing.push(Kind::FrameGeneration.bucket(), false, at(100));
        timing.push(Kind::SwapPresent.bucket(), false, at(110));
        assert!(timing.pop(at(260)).is_none());
        assert!(timing.pop(at(260)).is_none());
        let call = timing.pop(at(260)).unwrap();
        let parts = call.longest().map(|(i, took)| (NAMES[i], took.as_millis())).collect::<Vec<_>>();
        assert_eq!(
            parts,
            [
                ("swap chain Present (including any Streamline hook)", 150),
                ("draining the submission worker", 100),
                ("preparing frame generation", 10),
            ]
        );
    }

    #[test]
    fn slow_submission_keeps_list_cap_and_result_slot_waits_separate() {
        let mut timing = Timing::<BUCKETS>::new();
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        timing.push(Place::Join as usize, true, at(0));
        timing.push(Kind::RelayResults.bucket(), false, at(0));
        assert!(timing.pop(at(130)).is_none());
        timing.push(Kind::RelayListCap.bucket(), false, at(130));
        assert!(timing.pop(at(230)).is_none());
        let call = timing.pop(at(230)).unwrap();
        let parts = call.longest().map(|(i, took)| (NAMES[i], took.as_millis())).collect::<Vec<_>>();
        assert_eq!(
            parts,
            [
                ("landing flights to free card result slots", 130),
                ("landing flights at the in-flight list cap", 100),
            ]
        );
    }
}
