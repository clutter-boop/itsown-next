//! The pipeline jobs the title actually asked for before and just after
//! building its render phases. The creation list is not such a trace: the
//! title creates permutations for worlds a run never sees. Keep a small
//! first-use list beside it, scoped to this executable, so a subsequent run
//! can spend its warmup on the initialization passes and first views rather
//! than on every known permutation.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

use larp_pipeline::first_use::{AFTER_LIMIT, BEFORE_LIMIT, Key, Profile};

const AFTER_FRAMES: u64 = 600;
/// Loading and the menu draw tens of times per frame; the first measured
/// world interval drew 3,760. Use the existing meter rather than count
/// again on recording threads, and keep the first uses before it reports.
const WORLD_DRAWS_PER_FRAME: f64 = 1_000.0;

struct Window {
    phases: AtomicU64,
    world: AtomicU64,
}

impl Window {
    fn new() -> Self {
        Self { phases: AtomicU64::new(u64::MAX), world: AtomicU64::new(u64::MAX) }
    }

    fn start_world(&self, frame: u64, draws_per_frame: f64) -> bool {
        self.phases.load(Relaxed) != u64::MAX
            && draws_per_frame >= WORLD_DRAWS_PER_FRAME
            && self.world.compare_exchange(u64::MAX, frame, Relaxed, Relaxed).is_ok()
    }

    fn complete(&self, frame: u64) -> bool {
        let world = self.world.load(Relaxed);
        world != u64::MAX && frame >= world.saturating_add(AFTER_FRAMES)
    }
}

pub(super) struct Hot {
    pub(super) keys: Vec<Key>,
    done: HashMap<String, AtomicBool>,
    pub(super) ready: AtomicU64,
    pub(super) failed: AtomicU64,
}

impl Hot {
    fn new(keys: Vec<Key>) -> Option<Self> {
        let done: HashMap<_, _> = keys.iter().map(|key| {
            let host = if key.quad { super::make::quad_key(&key.base) } else { key.base.clone() };
            (host, AtomicBool::new(false))
        }).collect();
        if done.len() != keys.len() {
            return None;
        }
        Some(Self { keys, done, ready: AtomicU64::new(0), failed: AtomicU64::new(0) })
    }

    pub(super) fn contains(&self, key: &str) -> bool {
        self.done.contains_key(key)
    }

    pub(super) fn finished(&self, key: &str, ready: bool) {
        if let Some(done) = self.done.get(key)
            && !done.swap(true, Relaxed)
        {
            let count = if ready { &self.ready } else { &self.failed };
            count.fetch_add(1, Relaxed);
        }
    }

    pub(super) fn remaining(&self) -> u64 {
        (self.keys.len() as u64).saturating_sub(self.ready.load(Relaxed) + self.failed.load(Relaxed))
    }
}

struct Session {
    path: PathBuf,
    hot: Option<Hot>,
    record: Mutex<Profile>,
    window: Window,
    saved: AtomicBool,
    save_lock: Mutex<()>,
}

static SESSION: OnceLock<Session> = OnceLock::new();

pub(super) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_PIPELINE_HOT_WARMUP").as_deref() != Ok("0"))
}

/// Called before the title runs and only with a render-phases hook: on
/// other builds there isn't a reliable point to separate entry from menu,
/// so the existing warmup stays in force.
pub(super) fn start(build: &str) {
    if !on() {
        return;
    }
    let Some(dir) = super::blobs::dir() else { return };
    let path = dir.join(format!("first-use-{build}.txt"));
    let hot = if super::created::can_replay(dir) {
        std::fs::read_to_string(&path).ok().and_then(|text| Profile::decode(&text)).and_then(Hot::new)
    } else {
        None
    };
    let _ = SESSION.set(Session {
        path,
        hot,
        record: Mutex::new(Profile::default()),
        window: Window::new(),
        saved: AtomicBool::new(false),
        save_lock: Mutex::new(()),
    });
}

pub(super) fn hot() -> Option<&'static Hot> {
    SESSION.get()?.hot.as_ref().filter(|_| super::make::hot_replayable() != Some(false))
}

pub(super) fn mode() -> &'static str {
    match SESSION.get() {
        Some(s) if s.hot.is_some() && super::make::hot_replayable() == Some(true) => "hot",
        Some(s) if s.hot.is_some() && super::make::hot_replayable().is_none() => "hot_validating",
        Some(_) => "full_collecting",
        None if on() => "full_unavailable",
        None => "full_disabled",
    }
}

pub(super) fn phases_done() {
    if let Some(s) = SESSION.get() {
        let _ = s.window.phases.compare_exchange(u64::MAX, crate::frame::current(), Relaxed, Relaxed);
    }
}

pub(super) fn note_draw_rate(draws_per_frame: f64) {
    let Some(s) = SESSION.get() else { return };
    let frame = crate::frame::current();
    if s.window.start_world(frame, draws_per_frame) {
        tracing::info!(frame, draws_per_frame, sample_frames = AFTER_FRAMES, "pipeline warmup: early-world sampling window started");
    }
}

pub(super) fn first_ask(base: &str, quad: bool, frame: u64) {
    let Some(s) = SESSION.get() else { return };
    if s.window.complete(frame) {
        return;
    }
    let mut record = s.record.lock().unwrap_or_else(|e| e.into_inner());
    let (keys, limit) = if frame < s.window.phases.load(Relaxed) {
        (&mut record.before, BEFORE_LIMIT)
    } else {
        (&mut record.after, AFTER_LIMIT)
    };
    if keys.len() < limit {
        keys.push(Key { base: base.to_owned(), quad });
    }
}

pub(super) fn waiting() -> bool {
    SESSION.get().is_some_and(|s| {
        !s.saved.load(Relaxed) && s.window.complete(crate::frame::current())
    })
}

#[cfg(test)]
#[test]
fn loading_frames_do_not_expire_the_world_sample() {
    let window = Window::new();
    assert!(!window.start_world(10, 4_000.0));
    window.phases.store(20, Relaxed);
    assert!(!window.start_world(1_000, 12.0));
    assert!(!window.complete(1_000));
    assert!(window.start_world(1_001, 3_760.0));
    assert!(!window.start_world(1_002, 4_000.0));
    assert!(!window.complete(1_600));
    assert!(window.complete(1_601));
}

/// Save only a complete sample, and only after the creation list is saved.
/// A launch that never enters the world must not overwrite a usable trace
/// with its menu, nor should an interrupted write leave a partial hot set.
/// The existing cache writer (and shutdown) do the I/O, never a draw.
pub(super) fn save() {
    if !waiting() {
        return;
    }
    let Some(s) = SESSION.get() else { return };
    let _saving = s.save_lock.lock().unwrap_or_else(|e| e.into_inner());
    if s.saved.load(Relaxed) {
        return;
    }
    let (text, before, after) = {
        let record = s.record.lock().unwrap_or_else(|e| e.into_inner());
        if record.before.is_empty() || record.after.is_empty() {
            s.saved.store(true, Relaxed);
            return;
        }
        (record.encode(), record.before.len(), record.after.len())
    };
    let temp = s.path.with_extension("tmp");
    match std::fs::write(&temp, text).and_then(|()| std::fs::rename(&temp, &s.path)) {
        Ok(()) => {
            s.saved.store(true, Relaxed);
            tracing::info!(before, after, "pipeline warmup: first-use profile saved for the next launch");
        }
        Err(error) => tracing::warn!(%error, "pipeline warmup: first-use profile not saved"),
    }
}
