//! The submission thread (on by default; `LARP_SUBMIT_THREAD=0` turns it
//! off): the
//! title's submissions prepared and sent to the card on a thread of the
//! layer's, in the order they were made, instead of inside the title's
//! `ExecuteCommandLists` (design: `docs/design/async-submit.md`).
//!
//! With submissions sent ahead (`crate::host::late`) the title's call does
//! not wait for the card, but it prepared the submission itself: the
//! write-watch asking, each list's deferred fills and refreshes, the
//! uploads and copies ahead of the lists, the card copy plan, the host's
//! `ExecuteCommandLists` (`Host::execute_late`): 5 to 15 ms a frame in
//! the city, on the thread the title's render thread waits for. That path
//! already runs off the title's threads where a held queue is released
//! (`crate::queue::release_held`); here every call of it goes to one thread
//! ([`send`]), in the order of the calls.
//!
//! What must see those submissions as sent waits for the thread to have
//! sent everything handed to it so far ([`drain`]):
//! - a queue's signal of a fence while submissions are handed and not sent
//!   is handed too, behind them (`crate::queue`'s `signal`);
//! - a settle (`crate::host::settle_now`: a fence the title blocks on, a
//!   memory value a queue waits for, a resize), before it looks at the
//!   flights in the air;
//! - the title's present, after it has run what the queues hold and before
//!   it presents: so nothing is handed across a frame.
//!
//! The thread itself never waits for itself: a drain on it returns at
//! once. It drops the line's lock before running a job, which can hand
//! more jobs to the same line.

use std::cell::Cell;
use std::collections::VecDeque;
use std::sync::{Condvar, Mutex, OnceLock};

type Job = Box<dyn FnOnce() + Send>;

struct Line {
    jobs: VecDeque<Job>,
    /// A job is being run.
    busy: bool,
    /// The thread could not be started, or stopped: everything runs where
    /// it is asked.
    dead: bool,
}

static LINE: Mutex<Line> = Mutex::new(Line { jobs: VecDeque::new(), busy: false, dead: false });
/// A job was handed.
static HANDED: Condvar = Condvar::new();
/// The line is empty and nothing runs.
static EMPTIED: Condvar = Condvar::new();

thread_local! {
    /// Whether this is the submission thread.
    static HERE: Cell<bool> = const { Cell::new(false) };
}

/// Moves what is not `Send` by its type but is handed whole to the one
/// thread that uses it next (detached host lists: their D3D12 objects are
/// free-threaded, and nothing else holds them).
pub(crate) struct Moved<T>(pub(crate) T);
// SAFETY: see above; the value is used by one thread at a time.
unsafe impl<T> Send for Moved<T> {}

/// Whether the submission thread is on: by default, with submissions sent
/// ahead (`crate::host::late`, so not with `LARP_GPU_TIMING`), unless
/// `LARP_SUBMIT_THREAD=0`; any other value, or none, leaves it on. The `=0`
/// is the escape hatch for an A/B run or an ordering bug (a hang, a wrong
/// fence): it puts every submission back inside the title's call.
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = !std::env::var("LARP_SUBMIT_THREAD").is_ok_and(|v| v.trim() == "0") && crate::host::late();
        if on {
            tracing::info!(
                "submissions: prepared and sent on the layer's submission thread, in order (on by default; LARP_SUBMIT_THREAD=0 turns it off)"
            );
        }
        on
    })
}

/// Whether this thread is the submission thread.
pub(crate) fn here() -> bool {
    HERE.get()
}

fn lock() -> std::sync::MutexGuard<'static, Line> {
    LINE.lock().unwrap_or_else(|e| e.into_inner())
}

/// Jobs waiting behind the running one, without delaying a cap wait to sample them.
pub(crate) fn queued_jobs() -> Option<usize> {
    LINE.try_lock().ok().map(|line| line.jobs.len())
}

#[cfg(test)]
pub(crate) fn warp_status() -> String {
    match LINE.try_lock() {
        Ok(line) => format!("depth={}, busy={}, dead={}", line.jobs.len(), line.busy, line.dead),
        Err(error) => format!("submitter line unavailable: {error}"),
    }
}

fn started() -> bool {
    static STARTED: OnceLock<bool> = OnceLock::new();
    *STARTED.get_or_init(|| {
        let spawned = std::thread::Builder::new().name("larp-submit".into()).spawn(|| {
            crate::host::frame_thread();
            HERE.set(true);
            larp_tracy::title_thread_name("layer: submits");
            run();
        });
        match spawned {
            Ok(_) => true,
            Err(e) => {
                tracing::warn!("submissions: no submission thread ({e}); submitted where the title asks");
                lock().dead = true;
                false
            }
        }
    })
}

fn run() {
    let mut line = lock();
    loop {
        let Some(job) = line.jobs.pop_front() else {
            EMPTIED.notify_all();
            line = HANDED.wait(line).unwrap_or_else(|e| e.into_inner());
            continue;
        };
        line.busy = true;
        drop(line);
        let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(job));
        line = lock();
        line.busy = false;
        if ran.is_err() {
            // What is left runs where it is asked from now on, and those
            // waiting for the line are let go.
            tracing::error!("submissions: a submission panicked on the submission thread; it is stopped");
            line.dead = true;
            let left: Vec<Job> = line.jobs.drain(..).collect();
            EMPTIED.notify_all();
            drop(line);
            for job in left {
                job();
            }
            return;
        }
    }
}

/// Hands `job` to the submission thread, behind what it was handed before.
/// A job that moves a fence can itself run a pass of
/// [`crate::queue::release_held`]. Even there, newly released work joins the
/// tail: an earlier pass may already have handed lists and a fence signal
/// from the same title queue, and running the new work inline would jump
/// ahead of both. In the WARP submission stress the card finished all its
/// work but the title fence stayed at 91 waiting for 92: a later signal
/// can land first and the older one can store the smaller value after it.
/// Taking the line's lock only to append, not draining the line or running
/// its jobs, is safe under the release lock. The job comes back to run in
/// the caller only when the thread is off or unavailable.
pub(crate) fn send(job: Job) -> Option<Job> {
    if !on() || !started() {
        return Some(job);
    }
    let mut line = lock();
    if line.dead {
        return Some(job);
    }
    line.jobs.push_back(job);
    drop(line);
    HANDED.notify_one();
    None
}

/// Hands `item` to `run` behind what the thread holds if it holds anything
/// (or runs a job now); else gives the item back to run in the caller's
/// order, which is then the same. A job releasing a held queue counts as
/// busy too: its signal belongs behind any runs it just appended and the
/// work an earlier release already handed, not inside the current job.
pub(crate) fn behind_handed<T: Send + 'static>(item: T, run: impl FnOnce(T) + Send + 'static) -> Option<T> {
    if !on() {
        return Some(item);
    }
    let mut line = lock();
    if line.dead || (line.jobs.is_empty() && !line.busy) {
        return Some(item);
    }
    line.jobs.push_back(Box::new(move || run(item)));
    drop(line);
    HANDED.notify_one();
    None
}

/// Waits until the thread has run everything handed to it so far. At once
/// on the thread itself, or with the thread off.
pub(crate) fn drain() {
    if !on() || here() {
        return;
    }
    let _zone = larp_tracy::zone!("submissions: wait for the submission thread");
    let _wait = crate::submitzones::within(crate::submitzones::Kind::SubmitDrain);
    let mut line = lock();
    while !line.dead && (line.busy || !line.jobs.is_empty()) {
        line = EMPTIED.wait(line).unwrap_or_else(|e| e.into_inner());
    }
}
