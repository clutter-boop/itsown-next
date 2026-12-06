//! The title's `Sleep`, passed to the host with the call's place in the
//! title noted for the frame's waits (`larp_gpu::framewaits`): its
//! polls sleep where its render thread ends a frame and where one of its
//! pools has run out, and only the place tells those apart.
#![allow(non_snake_case)]

use std::cell::Cell;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};

use crate::{HleModule, hle_export, runtime};

/// The fence-memory poll yields with `Sleep(0)`, but that call carries no
/// fence or known return address. Keep zero sleeps by return offset so a
/// trace can distinguish the fence's site from other yields. Unlike the
/// timed sleep report, this needs no clocks and is on in every build.
static ZERO_SITES: [(AtomicUsize, AtomicU64); 16] =
    [const { (AtomicUsize::new(0), AtomicU64::new(0)) }; 16];
static OTHER_ZEROES: AtomicU64 = AtomicU64::new(0);

thread_local! {
    /// Repeated passes of a poll on one thread don't walk the sites again.
    static LAST_ZERO: Cell<Option<(usize, &'static AtomicU64)>> = const { Cell::new(None) };
}

fn count_zero(at: usize) {
    let count = match LAST_ZERO.get() {
        Some((last, count)) if last == at => count,
        _ => {
            let count = ZERO_SITES.iter().find_map(|(site, count)| {
                let seen = match site.load(Relaxed) {
                    0 => site.compare_exchange(0, at, Relaxed, Relaxed).err().unwrap_or(at),
                    seen => seen,
                };
                (seen == at).then_some(count)
            }).unwrap_or(&OTHER_ZEROES);
            LAST_ZERO.set(Some((at, count)));
            count
        }
    };
    count.fetch_add(1, Relaxed);
}

/// Nonzero counts for this report window; zero offsets (no title base or
/// below it) aren't counted, and sites beyond the table share one count.
pub(super) fn take_zero_sleeps() -> String {
    let mut sites: Vec<_> = ZERO_SITES
        .iter()
        .filter_map(|(site, count)| {
            let n = count.swap(0, Relaxed);
            (n != 0).then(|| (site.load(Relaxed), n))
        })
        .collect();
    sites.sort_unstable_by_key(|&(at, n)| (std::cmp::Reverse(n), at));
    let mut sites: Vec<_> = sites.into_iter().map(|(at, n)| format!("+{at:#x}={n}")).collect();
    let other = OTHER_ZEROES.swap(0, Relaxed);
    if other != 0 {
        sites.push(format!("further sites={other}"));
    }
    sites.join(", ")
}

/// `Sleep(ms)`: the return address is the place, and it is on the stack
/// only here, before any frame of ours.
#[unsafe(naked)]
extern "system" fn Sleep(_ms: u32) {
    core::arch::naked_asm!("mov rdx, [rsp]", "jmp {from}", from = sym sleep_from)
}

/// `Sleep(ms)` called from `caller`.
extern "system" fn sleep_from(ms: u32, caller: usize) {
    // An offset past the image's end is a caller above the title, and
    // reads as one.
    let place = runtime::main_image().and_then(|base| caller.checked_sub(base)).unwrap_or(0);
    if ms == 0 && place != 0 {
        count_zero(place);
    }
    // SAFETY: plain wait.
    larp_gpu::framewaits::title_sleep(place, ms, || unsafe { windows_sys::Win32::System::Threading::Sleep(ms) });
}

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "waits",
        dlls: &["kernel32.dll", "kernelbase.dll", "api-ms-win-core-synch-*"],
        exports: vec![hle_export!(Sleep)],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zero_sleep_counts_follow_the_return_offset_and_reset_between_reports() {
        count_zero(0x123);
        count_zero(0x123);
        count_zero(0x456);
        count_zero(0x123);
        assert_eq!(take_zero_sleeps(), "+0x123=3, +0x456=1");
        assert_eq!(take_zero_sleeps(), "");
        count_zero(0x123);
        assert_eq!(take_zero_sleeps(), "+0x123=1");
    }
}
