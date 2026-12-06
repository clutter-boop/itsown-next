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
    /// Start of the early-world sampling window, not a statement that the
    /// first world frame has presented. The title loads more after this.
    phases: AtomicU64,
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
        phases: AtomicU64::new(u64::MAX),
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
        let _ = s.phases.compare_exchange(u64::MAX, crate::frame::current(), Relaxed, Relaxed);
    }
}

pub(super) fn first_ask(base: &str, quad: bool, frame: u64) {
    let Some(s) = SESSION.get() else { return };
    let phases = s.phases.load(Relaxed);
    if frame >= phases.saturating_add(AFTER_FRAMES) {
        return;
    }
    let mut record = s.record.lock().unwrap_or_else(|e| e.into_inner());
    let (keys, limit) = if frame < phases {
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
        !s.saved.load(Relaxed) && crate::frame::current() >= s.phases.load(Relaxed).saturating_add(AFTER_FRAMES)
    })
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
