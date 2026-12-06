//! Under card memory pressure, keep the description and shader bindings
//! of an idle pipeline, but let its driver's pipeline state go. A list
//! holds that state from its first binding until its recording is given
//! back; the next list to bind an evicted pipeline makes it from the
//! existing blob cache. On by default; `LARP_PIPELINE_EVICT=0` turns it off.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock, Weak};

use windows::Win32::Graphics::Direct3D12::ID3D12PipelineState;
use windows::core::Interface;

use super::{blobs, host::HostPipeline, make::Pending, profile};
use crate::host::{HostList, coarse_ms};

#[path = "idle.rs"]
mod idle;
use idle::Resident;

const DEFAULT_MINUTES: u64 = 5;

/// The idle interval (five minutes unless `LARP_PIPELINE_EVICT_MINUTES`
/// sets it), or none with `LARP_PIPELINE_EVICT=0`.
pub(crate) fn idle_ms() -> Option<u64> {
    static IDLE: OnceLock<Option<u64>> = OnceLock::new();
    *IDLE.get_or_init(|| {
        let switch = std::env::var_os("LARP_PIPELINE_EVICT");
        if !idle::enabled(switch.as_deref()) {
            tracing::info!("pipeline eviction: off (LARP_PIPELINE_EVICT=0)");
            return None;
        }
        let minutes = std::env::var("LARP_PIPELINE_EVICT_MINUTES")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .filter(|&n| n != 0 && n <= u64::MAX / 60_000)
            .unwrap_or(DEFAULT_MINUTES);
        tracing::info!(
            "pipeline eviction: on by default; idle interval {minutes} minutes, only above the card memory target; \
             LARP_PIPELINE_EVICT=0 turns it off"
        );
        Some(minutes * 60_000)
    })
}

pub(crate) enum Pso {
    Fixed(ID3D12PipelineState),
    Evictable(Arc<Slot>),
}

pub(crate) struct Slot {
    owner: Weak<Pending>,
    blob: String,
    state: Mutex<Option<Arc<Resident<ID3D12PipelineState>>>>,
}

/// The list holds this from its first bind. The slot gives the binding a
/// stable identity, even if the driver reuses an evicted PSO's address.
struct Held {
    resident: Arc<Resident<ID3D12PipelineState>>,
    _slot: Arc<Slot>,
}

impl Drop for Held {
    fn drop(&mut self) {
        self.resident.used(coarse_ms());
    }
}

impl Pso {
    pub(super) fn new(
        pso: ID3D12PipelineState,
        blob: String,
        owner: Option<&Arc<Pending>>,
    ) -> Self {
        if let Some(owner) = owner
            && idle_ms().is_some()
            && blobs::dir().is_some()
        {
            Self::Evictable(Arc::new(Slot {
                owner: Arc::downgrade(owner),
                blob,
                state: Mutex::new(Some(Resident::new(pso, coarse_ms()))),
            }))
        } else {
            Self::Fixed(pso)
        }
    }

    /// Includes only pipelines that [`Pending`] kept (not one made just
    /// to fill the cache at startup).
    pub(super) fn track(&self, warmed: bool) {
        if let Self::Evictable(slot) = self {
            SLOTS
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push_back(Tracked {
                    slot: Arc::downgrade(slot),
                    warmed,
                });
        }
    }

    pub(crate) fn id(&self) -> usize {
        match self {
            Self::Fixed(pso) => pso.as_raw() as usize,
            Self::Evictable(slot) => Arc::as_ptr(slot) as usize,
        }
    }

    pub(super) fn blob_name(&self) -> Option<&str> {
        match self {
            Self::Fixed(_) => None,
            Self::Evictable(slot) => Some(&slot.blob),
        }
    }

    /// Called on a change of pipeline, not for draws that use the list's
    /// current binding. An evicted one is made by the first thread to
    /// bind it, and others asking for that pipeline wait for its answer.
    pub(crate) fn bind(&self, list: &HostList, pipeline: &HostPipeline) -> bool {
        match self {
            Self::Fixed(pso) => {
                // SAFETY: an open list and a live pipeline.
                unsafe { list.list.SetPipelineState(pso) };
                list.keep(pso);
            }
            Self::Evictable(slot) => {
                let held = {
                    let mut state = slot.state.lock().unwrap_or_else(|e| e.into_inner());
                    let Some(pso) = Resident::get_or_rebuild(&mut state, || {
                        let pso = slot.owner.upgrade()?.rebuild(pipeline)?;
                        REBUILT.fetch_add(1, Relaxed);
                        Some(Resident::new(pso, coarse_ms()))
                    }) else {
                        return false;
                    };
                    Held {
                        resident: pso.clone(),
                        _slot: slot.clone(),
                    }
                };
                // SAFETY: an open list and a PSO held through its last use.
                unsafe { list.list.SetPipelineState(&held.resident.value) };
                list.hold_once(self.id(), held);
            }
        }
        true
    }
}

impl Slot {
    fn evict(&self, now: u64, idle: u64, disk_looks: &mut usize) -> Option<u64> {
        let eligible = |state: &mut Option<_>| {
            // The slot has the only reference once all lists using the
            // PSO have been discarded or returned after their fences.
            state
                .as_mut()
                .is_some_and(|pso| Resident::can_evict(pso, now, idle))
        };
        if !eligible(&mut *self.state.try_lock().ok()?) {
            return None;
        }
        // The disk look need not hold up a recording thread; check again
        // afterwards in case a list has bound the pipeline meanwhile.
        *disk_looks -= 1;
        let bytes = blobs::disk_bytes(&self.blob)?;
        let old = {
            let mut state = self.state.try_lock().ok()?;
            if !eligible(&mut state) {
                return None;
            }
            state.take()
        };
        drop(old);
        Some(bytes)
    }
}

struct Tracked {
    slot: Weak<Slot>,
    /// A pipeline kept live for the load and first views of the world,
    /// even when those start after the configured idle interval.
    warmed: bool,
}

static SLOTS: Mutex<VecDeque<Tracked>> = Mutex::new(VecDeque::new());
static EVICTED: AtomicU64 = AtomicU64::new(0);
static BLOB_BYTES: AtomicU64 = AtomicU64::new(0);
static REBUILT: AtomicU64 = AtomicU64::new(0);

/// At the process memory line: look at the same card use and target the
/// layer's texture heaps go by. Limit both the look and the work done on
/// this submitting thread; the next line carries on around the list.
pub(crate) fn sweep() {
    let Some(idle) = idle_ms() else { return };
    let figures = crate::cardmem::figures();
    let over = figures.is_some_and(|f| f.used > f.target());
    if over {
        const LOOK: usize = 1024;
        const DISK_LOOKS: usize = 16;
        let batch = {
            let mut slots = SLOTS.lock().unwrap_or_else(|e| e.into_inner());
            let n = slots.len().min(LOOK);
            slots.drain(..n).collect::<Vec<_>>()
        };
        let now = coarse_ms();
        let warming_world = profile::warming_world();
        let (mut disk_looks, mut looked) = (DISK_LOOKS, 0);
        for entry in &batch {
            looked += 1;
            if entry.warmed && warming_world {
                continue;
            }
            if let Some(bytes) = entry
                .slot
                .upgrade()
                .and_then(|slot| slot.evict(now, idle, &mut disk_looks))
            {
                EVICTED.fetch_add(1, Relaxed);
                BLOB_BYTES.fetch_add(bytes, Relaxed);
            }
            if disk_looks == 0 {
                break;
            }
        }
        let mut slots = SLOTS.lock().unwrap_or_else(|e| e.into_inner());
        let mut batch = batch.into_iter();
        slots.extend(
            batch
                .by_ref()
                .take(looked)
                .filter(|s| s.slot.strong_count() != 0),
        );
        for slot in batch.rev() {
            slots.push_front(slot);
        }
    }
    let evicted = EVICTED.load(Relaxed);
    let rebuilt = REBUILT.load(Relaxed);
    let blob_mib = BLOB_BYTES.load(Relaxed) as f64 / (1 << 20) as f64;
    let pressure = figures.map_or_else(
        || "card use and target not reported".to_owned(),
        |f| {
            let compares = if over {
                "above target"
            } else {
                "at or below target"
            };
            format!(
                "card use {} MiB, target {} MiB ({compares})",
                f.used >> 20,
                f.target() >> 20
            )
        },
    );
    tracing::info!(
        "pipeline eviction: evicted {evicted} pipelines, rebuilt {rebuilt} pipelines since start; \
         evicted cache blobs {blob_mib:.1} MiB; {pressure}"
    );
}
