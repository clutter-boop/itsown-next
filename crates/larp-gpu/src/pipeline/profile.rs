//! The pipeline jobs the title actually asked for before and just after
//! building its render phases. The creation list is not such a trace: the
//! title creates permutations for worlds a run never sees. Keep a small
//! first-use list beside it, scoped to this executable, so a subsequent run
//! can spend its warmup on the initialization passes and first views rather
//! than on every known permutation.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

use larp_pipeline::first_use::{AFTER_LIMIT, BEFORE_LIMIT, Key, Profile, variant_path};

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
    const fn new() -> Self {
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

    fn in_world(&self, frame: u64) -> bool {
        let world = self.world.load(Relaxed);
        world != u64::MAX && frame >= world
    }
}

pub(super) struct Hot {
    pub(super) trace: Vec<Key>,
    plan: OnceLock<HotPlan>,
    pub(super) ready: AtomicU64,
    pub(super) failed: AtomicU64,
}

struct HotPlan {
    keys: Vec<Key>,
    done: HashMap<String, AtomicBool>,
    slow_count: usize,
}

impl Hot {
    fn new(trace: Vec<Key>) -> Self {
        Self { trace, plan: OnceLock::new(), ready: AtomicU64::new(0), failed: AtomicU64::new(0) }
    }

    /// The history feeder resolves learned keys before validating replay.
    /// Publish one immutable plan for both the workers and the gate, so
    /// promoted entries are counted and retained just like trace entries.
    pub(super) fn publish_plan(&self, keys: Vec<Key>, slow_count: usize) -> Option<&[Key]> {
        let done: HashMap<_, _> = keys.iter().map(|key| {
            let host = if key.quad { super::make::quad_key(&key.base) } else { key.base.clone() };
            (host, AtomicBool::new(false))
        }).collect();
        if done.len() != keys.len() {
            return None;
        }
        self.plan.set(HotPlan { keys, done, slow_count }).ok()?;
        Some(&self.plan.get()?.keys)
    }

    pub(super) fn selected(&self) -> usize {
        self.plan.get().map_or(self.trace.len(), |plan| plan.keys.len())
    }

    pub(super) fn selected_slow(&self) -> usize {
        self.plan.get().map_or(0, |plan| plan.slow_count)
    }

    pub(super) fn contains(&self, key: &str) -> bool {
        self.plan.get().is_some_and(|plan| plan.done.contains_key(key))
    }

    pub(super) fn finished(&self, key: &str, ready: bool) {
        if let Some(done) = self.plan.get().and_then(|plan| plan.done.get(key))
            && !done.swap(true, Relaxed)
        {
            let count = if ready { &self.ready } else { &self.failed };
            count.fetch_add(1, Relaxed);
        }
    }

    pub(super) fn remaining(&self) -> u64 {
        (self.selected() as u64).saturating_sub(self.ready.load(Relaxed) + self.failed.load(Relaxed))
    }
}

struct Session {
    build: String,
    cache: OnceLock<Replay>,
    full_menu_done: AtomicBool,
    full_render_done: AtomicBool,
    record: Mutex<Profile>,
    saved: AtomicBool,
    save_lock: Mutex<()>,
}

struct Replay {
    path: PathBuf,
    identity: &'static str,
    hot: Option<Hot>,
}

static SESSION: OnceLock<Session> = OnceLock::new();
static SHADERS: OnceLock<PathBuf> = OnceLock::new();
// The full gate can still learn slow waits when hot replay is disabled.
// Both use the same world marker so they agree on where loading ends.
static WINDOW: Window = Window::new();

/// Keeps the first-use profile in the already validated shader cache
/// directory, so clearing the translations also clears the profile.
pub fn use_profile_cache(dir: PathBuf) {
    let _ = SHADERS.set(dir);
}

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
    if super::blobs::dir().is_none() {
        return;
    }
    let _ = SESSION.set(Session {
        build: build.to_owned(),
        cache: OnceLock::new(),
        full_menu_done: AtomicBool::new(false),
        full_render_done: AtomicBool::new(false),
        record: Mutex::new(Profile::default()),
        saved: AtomicBool::new(false),
        save_lock: Mutex::new(()),
    });
}

pub(super) fn collecting() -> bool {
    SESSION.get().is_some()
}

/// Capture runs warm a different blob directory. Keep their proof
/// separate so a capture cannot force the next ordinary run to warm again.
/// Likewise, a profile for counted ray sites must not replace the one
/// for release translations, even though most shaders share entries.
fn profile_path(shaders: &Path, build: &str, capturing: bool, counted_sites: bool) -> PathBuf {
    variant_path(shaders, &format!("first-use-{build}"), capturing, counted_sites)
}

/// The first-use trace and slow waits are only meaningful for the same
/// translation and PSO environment. On diagnostics runs the counted
/// sites switch also qualifies the per-shader key.
pub(super) fn cache_identity() -> &'static str {
    static IDENTITY: OnceLock<String> = OnceLock::new();
    IDENTITY.get_or_init(|| {
        let fingerprint = blake3::Hash::from_bytes(*crate::shader_cache::build()).to_hex();
        let counted_sites = larp_shader::emit::sites::counted();
        format!("{fingerprint} {} counted_sites={counted_sites}", super::blobs::warmup_host())
    })
}

/// The first creation starts the feeder after the host's shader limits
/// are known. A prior trace counts only if a full gate already filled
/// this translation cache; a codegen upgrade must not move cold work
/// from the overlay onto the title's first recording threads. Keep the
/// trace with the translations, so deleting that cache also deletes
/// the proof, even if the creation history and PSO blobs remain.
pub(super) fn prepare() {
    let (Some(s), Some(shaders), Some(pipelines)) =
        (SESSION.get(), SHADERS.get(), super::blobs::dir()) else { return };
    let identity = cache_identity();
    let counted_sites = larp_shader::emit::sites::counted();
    let path = profile_path(shaders, &s.build, crate::pix::capturing(), counted_sites);
    let hot = if super::created::can_replay(pipelines) {
        std::fs::read_to_string(&path).ok()
            .and_then(|text| Profile::decode_for_cache(&text, identity)).map(Hot::new)
    } else {
        None
    };
    tracing::info!(cache_identity = %identity, can_replay = hot.is_some(), "pipeline warmup: checked first-use cache");
    let _ = s.cache.set(Replay { path, identity, hot });
}

pub(super) fn hot() -> Option<&'static Hot> {
    SESSION.get()?.cache.get()?.hot.as_ref().filter(|_| super::make::hot_replayable() != Some(false))
}

/// Whether the menu, render phases or first views of the world may still
/// need pipelines kept live during warmup.
pub(super) fn warming_world() -> bool {
    !WINDOW.complete(crate::frame::current())
}

pub(super) fn mode() -> &'static str {
    match SESSION.get() {
        Some(_) if hot().is_some() && super::make::hot_replayable() == Some(true) => "hot",
        Some(_) if hot().is_some() => "hot_validating",
        Some(s) if s.cache.get().is_some_and(|cache| cache.hot.is_some()) => "full_collecting",
        Some(_) => "full_cache_cold",
        None if on() => "full_unavailable",
        None => "full_disabled",
    }
}

/// Do not vouch for the cache from a partial launch or from a full
/// fallback whose history never finished listing. The menu can release
/// before a later batch arrives at render-phase creation, so require
/// both gates before a fresh trace can enable hot replay next time.
pub(super) fn full_gate_done(menu: bool) {
    if let Some(s) = SESSION.get() {
        let done = if menu { &s.full_menu_done } else { &s.full_render_done };
        done.store(true, Relaxed);
    }
}

pub(super) fn phases_done() {
    let _ = WINDOW.phases.compare_exchange(u64::MAX, crate::frame::current(), Relaxed, Relaxed);
}

pub(super) fn note_draw_rate(draws_per_frame: f64) {
    if !collecting() && !super::retain::on() {
        return;
    }
    let frame = crate::frame::current();
    if !WINDOW.in_world(frame) && WINDOW.start_world(frame, draws_per_frame) {
        super::retain::world_started(frame);
        if collecting() {
            tracing::info!(frame, draws_per_frame, sample_frames = AFTER_FRAMES, "pipeline warmup: early-world sampling window started");
        } else {
            tracing::info!(frame, draws_per_frame, "pipeline warmup: world-like draws detected");
        }
    }
}

pub(super) fn first_ask(base: &str, quad: bool, frame: u64) {
    let Some(s) = SESSION.get() else { return };
    if WINDOW.complete(frame) {
        return;
    }
    let mut record = s.record.lock().unwrap_or_else(|e| e.into_inner());
    let (keys, limit) = if frame < WINDOW.phases.load(Relaxed) {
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
        !s.saved.load(Relaxed) && WINDOW.complete(crate::frame::current()) && s.cache.get().is_some()
            && (super::make::hot_replayable() == Some(true)
                || (s.full_menu_done.load(Relaxed) && s.full_render_done.load(Relaxed)))
    })
}

#[cfg(test)]
#[test]
fn capture_and_diagnostics_profiles_have_different_paths() {
    let shaders = Path::new("shaders");
    let paths = [(false, false), (true, false), (false, true), (true, true)]
        .map(|(capturing, counted_sites)| profile_path(shaders, "title", capturing, counted_sites));
    assert_eq!(paths[0], shaders.join("first-use-title.txt"));
    assert_eq!(paths.iter().collect::<std::collections::BTreeSet<_>>().len(), 4);
    assert_eq!(paths.map(|path| path.with_extension("tmp")).into_iter()
        .collect::<std::collections::BTreeSet<_>>().len(), 4);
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

#[cfg(test)]
#[test]
fn world_marker_starts_at_the_first_qualifying_sample() {
    let window = Window::new();
    assert!(!window.start_world(10, 2_000.0));
    window.phases.store(20, Relaxed);
    assert!(!window.start_world(30, 999.0));
    assert!(!window.in_world(30));
    assert!(window.start_world(40, 1_000.0));
    assert!(!window.in_world(39));
    assert!(window.in_world(40));
    assert!(window.in_world(1_000));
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
    let Some(cache) = s.cache.get() else { return };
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
        (record.encode_for_cache(cache.identity), record.before.len(), record.after.len())
    };
    let temp = cache.path.with_extension("tmp");
    match std::fs::write(&temp, text).and_then(|()| std::fs::rename(&temp, &cache.path)) {
        Ok(()) => {
            s.saved.store(true, Relaxed);
            tracing::info!(before, after, "pipeline warmup: first-use profile saved for the next launch");
        }
        Err(error) => tracing::warn!(%error, "pipeline warmup: first-use profile not saved"),
    }
}
