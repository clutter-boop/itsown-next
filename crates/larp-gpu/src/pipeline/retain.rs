//! A full gate already visits earlier creations, but most graphics jobs
//! only validate that a blob exists and leave no live PSO. A blob hit
//! still needs a driver create on the first draw. Rebuild only the worst
//! measured gameplay offenders at the next gate, and keep those alive.
//! In hot replay they share the existing count and time budget. This is
//! not a proof that caches are warm or a reason to run more speculative
//! work in gameplay.

use std::io::Read;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

use larp_pipeline::first_use::{Slow, SlowEntry, variant_path};

struct Observed {
    slow: Slow,
    entry: SlowEntry,
    dirty: bool,
}

struct History {
    path: PathBuf,
    identity: &'static str,
    /// Immutable during a run; only the existing writer publishes new
    /// observations for the following launch.
    selected: Slow,
    observed: Mutex<Observed>,
    writer: Mutex<()>,
}

static HISTORY: OnceLock<History> = OnceLock::new();

pub(super) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_PIPELINE_RETAIN_SLOW").as_deref() != Ok("0"))
}

pub(super) fn load() {
    if !on() {
        return;
    }
    let Some(dir) = super::blobs::dir() else { return };
    let path = variant_path(&dir, "slow-graphics", crate::pix::capturing(), larp_shader::emit::sites::counted());
    // A full list's lowest wait is the cutoff for new observations.
    // Old driver timings must not exclude current hitches, even when
    // hot replay is disabled and the full gate uses this history alone.
    let identity = super::profile::cache_identity();
    let max_bytes = Slow::MAX_BYTES + identity.len() + 1;
    let mut text = String::new();
    let slow = std::fs::File::open(&path).and_then(|file| {
        file.take(max_bytes as u64 + 1).read_to_string(&mut text)
    }).ok().filter(|&len| len <= max_bytes)
        .and_then(|_| Slow::decode_for_cache(&text, identity)).unwrap_or_default();
    tracing::info!(selected = slow.len(), "pipeline warmup: loaded slow graphics history");
    let selected = slow.clone();
    let observed = Mutex::new(Observed { slow, entry: SlowEntry::default(), dirty: false });
    let _ = HISTORY.set(History { path, identity, selected, observed, writer: Mutex::new(()) });
}

pub(super) fn selected() -> Option<&'static Slow> {
    HISTORY.get().map(|history| &history.selected).filter(|slow| !slow.is_empty())
}

pub(super) fn note(frame: u64, key: &str, us: u64) {
    if let Some(history) = HISTORY.get() {
        let mut observed = history.observed.lock().unwrap_or_else(|e| e.into_inner());
        let Observed { slow, entry, dirty } = &mut *observed;
        *dirty |= entry.note(slow, frame, key, us);
    }
}

pub(super) fn world_started(frame: u64) {
    if let Some(history) = HISTORY.get() {
        let mut observed = history.observed.lock().unwrap_or_else(|e| e.into_inner());
        let Observed { slow, entry, dirty } = &mut *observed;
        *dirty |= entry.world_started(slow, frame);
    }
}

pub(super) fn waiting() -> bool {
    HISTORY.get().is_some_and(|history| history.observed.lock().unwrap_or_else(|e| e.into_inner()).dirty)
}

/// The creation writer saves the records and quad keys before this list.
/// Take a snapshot without holding the observation lock during I/O, so a
/// render thread learning a slow key will not wait behind a disk write.
pub(super) fn save() {
    let Some(history) = HISTORY.get() else { return };
    let _writer = history.writer.lock().unwrap_or_else(|e| e.into_inner());
    let text = {
        let mut observed = history.observed.lock().unwrap_or_else(|e| e.into_inner());
        if !std::mem::take(&mut observed.dirty) {
            return;
        }
        observed.slow.encode_for_cache(history.identity)
    };
    let temp = history.path.with_extension("tmp");
    let result = std::fs::create_dir_all(history.path.parent().unwrap())
        .and_then(|()| std::fs::write(&temp, text))
        .and_then(|()| std::fs::rename(&temp, &history.path));
    if let Err(error) = result {
        history.observed.lock().unwrap_or_else(|e| e.into_inner()).dirty = true;
        tracing::warn!(%error, "pipeline warmup: slow graphics history not saved");
    }
}
