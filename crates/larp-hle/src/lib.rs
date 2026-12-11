//! Our implementation of the Xbox system API surface.
//!
//! A title imports from three kinds of DLLs, and each gets its own policy:
//!
//! | kind | examples | handled by |
//! |------|----------|------------|
//! | Windows API sets the console shares with PC | `api-ms-win-core-synch-*`, `ws2_32.dll` | host pass-through, overridden here where console behaviour differs (paths, memory) |
//! | console-only system APIs | `xgameruntime.dll`, `xmem.dll`, `d3d12_xs.dll` | implemented here, in [`modules`] |
//! | anything else | | an unimplemented-import stub from the loader |
//!
//! Resolution order for every import: an implementation in [`modules`],
//! then the host if [`HostPolicy`] allows that DLL, then `Missing`.

mod host;
pub mod modules;
pub mod mouselook;
mod registry;
pub mod rainrange;
pub mod runtime;
pub mod settings;

pub use host::HostPolicy;
pub use registry::{HleExport, HleModule, registry};
pub use larp_gpu::bvh;
pub use larp_gpu::cardmem;
pub use larp_gpu::cardzones;
pub use larp_gpu::dlss;
pub use larp_gpu::dlssfg;
pub use larp_gpu::ffx;
pub use larp_gpu::fsr;
pub use larp_gpu::sharpen;
pub use larp_gpu::console;
pub use larp_gpu::copyback;
pub use larp_gpu::descriptor::translate_as_host;
pub use larp_gpu::reflex;
pub use larp_gpu::nvprofile;
pub use modules::xmem::alias_pool_pages;
pub use larp_gpu::title_wc_heap;
pub use larp_gpu::wcdemand;
pub use larp_gpu::descriptor::view_slot_freed;

/// Logs, once at the start, whether each feature is on, with its switch if it has one:
/// so a log always says what ran, without a look at the environment it was
/// started with. Each one's own line follows from asking it here.
pub fn report_defaults() {
    let state = |on: bool| if on { "on" } else { "off" };
    tracing::info!(
        "defaults: the submission thread {} (LARP_SUBMIT_THREAD=0 turns it off), \
         the non-blocking cleanup sweep {} (LARP_NONBLOCKING_SWEEP=0), the heap pass on it {} \
         (LARP_HEAP_PASS_SUBMIT=0), unchanged heap picks skipped {} (LARP_SKIP_UNCHANGED_HEAP_PICKS=0), \
         a GPU upload heap for the fed graphics heap {} (LARP_UPLOAD_HEAP=0), zlib \
         requests kept in the DirectStorage store {} (LARP_DSTORAGE_CACHE_ZLIB=0), DirectStorage reads straight into \
         mip buffers {} (LARP_DSTORAGE_DIRECT_MIP_READ=0), placed texture allocation sizes reused {} \
         (LARP_PLACED_TEXTURE_SIZE=0), the completed current staging arena reused {} (LARP_STAGING_REUSE_CURRENT=0), \
         physical pages committed when first mapped {} (LARP_XMEM_COMMIT_ON_MAP=0), \
         write-watch askings split by reservation {} (LARP_WATCH_SPLIT=0), the Reflex sleep before the game tick {} \
         (LARP_REFLEX_SLEEP=0), the heap slot shift load skipped where it can be {} (LARP_SKIP_HEAP_SHIFT=0), \
         constant and nested shader UMin/UMax clamps \
         folded {} (LARP_FOLD_CLAMPS=0), loop-invariant shader ops hoisted off, \
         the DXIL survey {} (LARP_DXIL_SURVEY=0), retained DXIL packed in RAM {} (LARP_DXIL_COMPRESS=0), \
         queued creation-list shader containers shared {} (LARP_SHARE_CREATED_SHADERS=0), \
         the creation-list shader index streamed {} (LARP_STREAM_SHADER_INDEX=0), \
         full-history shader containers streamed {} (LARP_STREAM_SHADER_READ=0), \
         the idle rumble worker parked {} (LARP_GAMEINPUT_IDLE_RUMBLE=0), the XMA decoder parked while no voice is \
         enabled {} (LARP_XMA_IDLE_DECODER=0), the first-use pipeline warmup {} (LARP_PIPELINE_HOT_WARMUP=0), \
         capped hot warmup continued before render phases {} (LARP_PIPELINE_HOT_TAIL=0), \
         live retention of slow graphics PSOs in warmup {} (LARP_PIPELINE_RETAIN_SLOW=0), \
         the memory commit census {} (LARP_COMMIT_CENSUS=0), adjacent duplicate host global barriers skipped {} \
         (LARP_DEDUP_GLOBAL_BARRIERS=0), redundant ray-tracing post-build UAV barriers skipped {} \
         (LARP_RT_SKIP_IDLE_BARRIER=0), the shared alias pool for card budgets below 16 GiB {} (LARP_ALIAS_SHARE=0), \
         already stamped descriptor frees skipped in the queue scan {} (LARP_SLOTFREE_STAMP_CURSOR=0)",
        state(larp_gpu::submission_thread()),
        state(larp_gpu::nonblocking_sweep()),
        state(larp_gpu::heap_pass_submit()),
        state(larp_gpu::skip_unchanged_heap_picks()),
        state(larp_gpu::upload_heap()),
        state(modules::dstorage::zlib_kept()),
        state(modules::dstorage::direct_mip_read()),
        state(larp_gpu::placed_texture_size()),
        state(larp_gpu::staging_reuse_current()),
        state(modules::xmem::commit_on_map()),
        state(larp_gpu::watch_split()),
        state(larp_gpu::reflex_sleep()),
        state(larp_gpu::skip_heap_shift()),
        state(larp_gpu::fold_clamps()),
        state(larp_gpu::dxil_survey()),
        state(larp_gpu::compress_dxil()),
        state(larp_gpu::share_created_shaders()),
        state(larp_gpu::stream_shader_index()),
        state(larp_gpu::stream_shader_read()),
        state(modules::gameinput::park_idle_rumble()),
        state(modules::audio::park_idle_decoder()),
        state(larp_gpu::pipeline_hot_warmup()),
        state(larp_gpu::pipeline_hot_tail()),
        state(larp_gpu::pipeline_retain_slow()),
        state(larp_gpu::commit_census()),
        state(larp_gpu::dedup_global_barriers()),
        state(larp_gpu::rt_skip_idle_barrier()),
        state(larp_gpu::alias_share_enabled()),
        state(larp_gpu::slotfree::stamp_cursor_enabled()),
    );
}
pub use larp_gpu::descriptor::view_slot_freeing;
pub use larp_gpu::heapfeed;
pub use larp_gpu::mips;
pub use larp_gpu::slotfree;
#[cfg(feature = "diagnostics")]
pub use larp_gpu::tableslots;
pub use larp_gpu::rootsize;
pub use larp_gpu::pager;
pub use larp_gpu::pieces;
pub use larp_gpu::streamed;
pub use larp_gpu::tablefill;
pub use larp_gpu::texevents;
pub use larp_gpu::wcheap;

use larp_loader::{ImportResolver, Provenance, Resolution};
use larp_pe::ImportSymbol;

/// Resolves a title's imports against our runtime and the host.
#[derive(Debug, Default)]
pub struct HleResolver {
    pub host: HostPolicy,
}

impl HleResolver {
    pub fn new(host: HostPolicy) -> Self {
        HleResolver { host }
    }

    /// Where an import would come from, without binding anything.
    pub fn classify(&self, dll: &str, symbol: &ImportSymbol) -> Option<Provenance> {
        match self.resolve(dll, symbol) {
            Resolution::Found { provenance, .. } => Some(provenance),
            Resolution::Missing => None,
        }
    }
}

impl ImportResolver for HleResolver {
    fn resolve(&self, dll: &str, symbol: &ImportSymbol) -> Resolution {
        // Ordinal imports look up `#n`.
        if let Some(address) = registry::lookup(dll, &symbol.to_string()) {
            return Resolution::Found {
                address,
                provenance: Provenance::Hle,
            };
        }
        match self.host.resolve(dll, symbol) {
            Some(address) => Resolution::Found {
                address,
                provenance: Provenance::Host,
            },
            None => Resolution::Missing,
        }
    }
}
