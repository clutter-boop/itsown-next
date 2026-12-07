//! The opt-in shipped-DXIL experiment, counted at the shader's first
//! translation (not per pipeline and not per cache miss). Refused shaders
//! still use the usual GFX10 cache; accepted ones are kept in the shader's
//! in-process cell only. In particular, a later run with the switch off
//! cannot pick up the experimental bytecode from disk.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

#[derive(Default)]
struct Counts {
    accepted: u64,
    refused: HashMap<&'static str, u64>,
    pending: bool,
    reported: Option<Instant>,
}

static COUNTS: Mutex<Option<Counts>> = Mutex::new(None);

pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let enabled = std::env::var_os("LARP_DXIL_TRANSLATE").is_some_and(|value| value == "1");
        if enabled {
            tracing::info!(
                "LARP_DXIL_TRANSLATE=1: trying shipped DXIL for raw-buffer compute shaders"
            );
        }
        enabled
    })
}

pub(crate) fn count(why: Option<&'static str>) {
    let mut guard = COUNTS.lock().unwrap_or_else(|e| e.into_inner());
    let counts = guard.get_or_insert_with(Counts::default);
    match why {
        Some(why) => *counts.refused.entry(why).or_default() += 1,
        None => counts.accepted += 1,
    }
    counts.pending = true;
}

/// Cumulative outcomes for compute shaders asked to translate, with the
/// most common refusals first. Called with the frame line, at most once a
/// minute while the totals change.
pub(crate) fn report() {
    if !on() {
        return;
    }
    let (accepted, reasons) = {
        let mut guard = COUNTS.lock().unwrap_or_else(|e| e.into_inner());
        let Some(counts) = guard.as_mut() else { return };
        if !counts.pending
            || counts
                .reported
                .is_some_and(|t| t.elapsed() < Duration::from_secs(60))
        {
            return;
        }
        counts.pending = false;
        counts.reported = Some(Instant::now());
        (
            counts.accepted,
            counts
                .refused
                .iter()
                .map(|(&why, &n)| (why, n))
                .collect::<Vec<_>>(),
        )
    };
    let mut reasons = reasons;
    let fallback = reasons.iter().map(|&(_, n)| n).sum::<u64>();
    reasons.sort_unstable_by(|(a, an), (b, bn)| bn.cmp(an).then_with(|| a.cmp(b)));
    let top = reasons
        .into_iter()
        .take(5)
        .map(|(why, n)| format!("{why}: {n}"))
        .collect::<Vec<_>>()
        .join(", ");
    tracing::info!(
        "DXIL translation: {accepted} compute shaders from shipped DXIL, {fallback} fell back to GFX10 (top reasons: {top})"
    );
}
