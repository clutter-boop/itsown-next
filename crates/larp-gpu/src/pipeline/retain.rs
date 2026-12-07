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

use larp_pipeline::first_use::Slow;

struct History {
    path: PathBuf,
    identity: &'static str,
    /// Immutable during a run; only the existing writer publishes new
    /// observations for the following launch.
    selected: Slow,
    observed: Mutex<(Slow, bool)>,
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
    let name = if crate::pix::capturing() { "slow-graphics-pix.txt" } else { "slow-graphics.txt" };
    let path = dir.join(name);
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
    let _ = HISTORY.set(History { path, identity, selected: slow.clone(), observed: Mutex::new((slow, false)), writer: Mutex::new(()) });
}

pub(super) fn selected() -> Option<&'static Slow> {
    HISTORY.get().map(|history| &history.selected).filter(|slow| !slow.is_empty())
}

pub(super) fn note(key: &str, us: u64) {
    if let Some(history) = HISTORY.get() {
        let mut observed = history.observed.lock().unwrap_or_else(|e| e.into_inner());
        if observed.0.record(key, us) {
            observed.1 = true;
        }
    }
}

pub(super) fn waiting() -> bool {
    HISTORY.get().is_some_and(|history| history.observed.lock().unwrap_or_else(|e| e.into_inner()).1)
}

/// The creation writer saves the records and quad keys before this list.
/// Take a snapshot without holding the observation lock during I/O, so a
/// render thread learning a slow key will not wait behind a disk write.
pub(super) fn save() {
    let Some(history) = HISTORY.get() else { return };
    let _writer = history.writer.lock().unwrap_or_else(|e| e.into_inner());
    let text = {
        let mut observed = history.observed.lock().unwrap_or_else(|e| e.into_inner());
        if !std::mem::take(&mut observed.1) {
            return;
        }
        observed.0.encode_for_cache(history.identity)
    };
    let temp = history.path.with_extension("tmp");
    let result = std::fs::create_dir_all(history.path.parent().unwrap())
        .and_then(|()| std::fs::write(&temp, text))
        .and_then(|()| std::fs::rename(&temp, &history.path));
    if let Err(error) = result {
        history.observed.lock().unwrap_or_else(|e| e.into_inner()).1 = true;
        tracing::warn!(%error, "pipeline warmup: slow graphics history not saved");
    }
}
