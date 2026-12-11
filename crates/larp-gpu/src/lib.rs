//! D3D12.X on host D3D12.
//!
//! D3D12.X records commands from code inlined into the title, which writes
//! packets into the command list while its put pointer is below a limit and
//! calls the list's method otherwise. Our lists keep the limits at zero, so
//! every command arrives here as a call, to be run on host D3D12. The
//! title's GPU addresses are CPU addresses (console memory is unified).
//!
//! [`device`] is the device object titles create, [`dxgi`] its adapter side,
//! [`resource`] heaps and resources, [`fence`] fences, [`queue`] command
//! queues, [`list`] command allocators and lists, [`descriptor`]
//! descriptor heaps, [`root`] root signatures, [`query`] query heaps,
//! [`signature`] command signatures, [`pipeline`] pipeline states,
//! [`frame`] frame pacing, [`object`] what all console graphics objects
//! share, [`console`] which console model the title sees. Planned:
//! `present` (swap chain).

mod submitter;
#[cfg(test)]
mod warp_submit;
mod submitzones;
pub mod framewaits;
#[cfg(feature = "aftermath")]
mod aftermath;
mod allocators;
mod askwhy;
mod texheap;
mod barriers;
mod byteviews;
pub mod nvprofile;
mod pix;
mod made;
mod mesh_dred;
mod heaps;
mod sparse;
pub mod cardmem;
mod hostmem;
mod poolheap;
pub mod heapfeed;
/// What ends the host's render passes, counted.
#[cfg(feature = "diagnostics")]
mod passes;
pub mod pager;
pub mod pieces;
/// Streamed mip levels on the card, under handles (in the title's memory's place).
pub mod mips;
mod bufobj;
/// The title's freed view slots, held back from its pool while lists in flight can name them.
pub mod slotfree;
/// Diagnostics: what each host descriptor shows, and those that show a destroyed object.
mod shows;
/// Diagnostics: the slots a material's texture-index table names, by what each names.
#[cfg(feature = "diagnostics")]
pub mod tableslots;
pub mod bvh;
pub mod dlss;
mod dxilsurvey;
pub mod dlssfg;
pub mod ffx;
pub mod fsr;
mod fsrfg;
pub mod capture;
pub mod console;
pub mod copyback;
#[cfg(feature = "diagnostics")]
mod constcheck;
#[cfg(feature = "diagnostics")]
pub mod passrec;
#[cfg(feature = "diagnostics")]
mod copystat;
pub mod descriptor;
pub mod device;
mod draw;
mod heap_pass;
pub mod dxgi;
pub mod fence;
pub mod frame;
mod finals;
pub mod cardzones;
mod fillclose;
mod formatviews;
mod halves;
mod host;
mod indirect;
pub mod list;
#[cfg(feature = "diagnostics")]
mod loopreport;
pub mod object;
pub mod overlay;
pub mod pipeline;
mod primitive;
pub mod query;
pub mod queue;
mod queues;
pub mod reflex;
pub mod streamline;
pub mod regions;
pub mod resource;
pub mod root;
pub mod rootsize;
mod rt;
mod sampler;
pub mod shader_cache;
pub mod shader_replace;
pub mod sharpen;
mod memory;
mod shadow;
mod safecopy;
mod staging;
#[cfg(feature = "diagnostics")]
mod nullviews;
#[cfg(feature = "diagnostics")]
mod skinstat;
pub mod signature;
pub mod texevents;
#[cfg(feature = "diagnostics")]
mod pickwatch;
#[cfg(feature = "diagnostics")]
mod texlevels;
mod texture;
mod titleviews;
mod planes;
mod stall;
pub mod streamed;
pub mod tablefill;
mod vmcalls;
mod watch;
pub mod wcheap;
pub mod wcdemand;
#[cfg(feature = "diagnostics")]
mod writers;

pub use host::{alt_enter, on_every_report, on_failure, on_frame_thread, on_report, on_window_input, window_input};
pub use hostmem::{title_physical_commit, title_physical_lock, title_physical_pages, title_wc_heap};
pub use titleviews::title_memory_view;
/// Whether the title's submissions are prepared and sent on the layer's
/// submission thread (`submitter`; on by default), for the startup line
/// of the defaults in effect.
pub fn submission_thread() -> bool {
    submitter::on()
}
/// Whether cleanup sweeps run without waiting for flights, for the startup defaults line.
pub fn nonblocking_sweep() -> bool {
    host::nonblocking_sweep()
}
/// Whether the fed graphics heap asks for a GPU upload heap (`heapfeed`;
/// on by default on x86-64), for the same line.
pub fn upload_heap() -> bool {
    heapfeed::upload_requested()
}
/// Whether the heap pass runs on the submission thread (on by default,
/// with it), for the same line.
pub fn heap_pass_submit() -> bool {
    draw::heap_pass_on_submit()
}
/// Whether heap slots whose picks did not change skip the bookkeeping.
pub fn skip_unchanged_heap_picks() -> bool {
    draw::skip_unchanged_heap_picks()
}
/// Whether placed textures reuse the size their allocation returned
/// instead of asking the driver again (`texevents`; on by default), for
/// the same line.
pub fn placed_texture_size() -> bool {
    texevents::placed_size_enabled()
}
/// Whether the alias pool shares its host copies on cards within the
/// budget threshold, for the startup defaults line.
pub fn alias_share_enabled() -> bool {
    cardmem::alias_share_enabled()
}
/// Whether the current staging arena is used again from its start once
/// the card has finished with it, before a new one is made (`staging`; on
/// by default), for the same line.
pub fn staging_reuse_current() -> bool {
    staging::reuse_current()
}
/// Whether adjacent identical host global barriers are kept once, for the
/// startup defaults line.
pub fn dedup_global_barriers() -> bool {
    barriers::dedup_globals_on()
}
/// Whether redundant post-build UAV barriers are skipped, for the startup defaults line.
pub fn rt_skip_idle_barrier() -> bool {
    rt::skip_idle_barrier()
}
/// Whether the driver's Reflex sleep before the game tick is given
/// (`reflex`; on by default), for the same line.
pub fn reflex_sleep() -> bool {
    reflex::sleeps()
}
/// Whether a write-watch asking the kernel does not answer whole is asked
/// again part by part (`watch`; on by default), for the same line.
pub fn watch_split() -> bool {
    watch::split_on()
}
/// Whether the DXIL declarations of the title's shaders are counted
/// (`dxilsurvey`; on by default), for the same line.
pub fn dxil_survey() -> bool {
    dxilsurvey::on()
}
/// Whether the layer packs its retained host DXIL in RAM (on by default),
/// for the startup defaults line. This does not select a translation.
pub fn compress_dxil() -> bool {
    pipeline::compress_dxil()
}
/// Whether the creation list shares the shader table's containers while
/// waiting for a save (on by default), for the startup defaults line.
pub fn share_created_shaders() -> bool {
    pipeline::share_created_shaders()
}
/// Whether the first creation-list save streams its shader index (on by
/// default), for the startup defaults line.
pub fn stream_shader_index() -> bool {
    pipeline::stream_shader_index()
}
/// Whether full-history warmup streams its shader containers (on by
/// default), for the startup defaults line.
pub fn stream_shader_read() -> bool {
    pipeline::stream_shader_read()
}
/// Whether a usable first-use profile limits the startup pipeline warmup
/// (on by default), for the startup defaults line.
pub fn pipeline_hot_warmup() -> bool {
    pipeline::hot_warmup()
}
/// Whether capped hot warmup continues before render phases are ready.
pub fn pipeline_hot_tail() -> bool {
    pipeline::hot_tail()
}
/// Whether warmup retains live graphics PSOs from previous slow
/// gameplay demands (on by default), for the startup defaults line.
pub fn pipeline_retain_slow() -> bool {
    pipeline::retain_slow()
}
/// Whether the periodic memory report gives the private working set and
/// the streaming arena's share of commit (on by default), for the single
/// startup line of the defaults in effect.
pub fn commit_census() -> bool {
    host::commit_census()
}
/// [`larp_shader::skip_heap_shift`], for the same line.
pub fn skip_heap_shift() -> bool {
    larp_shader::skip_heap_shift()
}
/// [`larp_shader::fold_clamps`], for the same line.
pub fn fold_clamps() -> bool {
    larp_shader::fold_clamps()
}
/// For the runtime's changes of mapping (`larp-hle` xmem): `f`, a call
/// that maps (`unmap` false) or takes away (true) a view of title memory,
/// timed with our own memory-map calls in diagnostics builds.
pub fn mapping_call<T>(unmap: bool, f: impl FnOnce() -> T) -> T {
    let _zone = if unmap {
        larp_tracy::zone!("title memory: unmap a view")
    } else {
        larp_tracy::zone!("title memory: map a view")
    };
    vmcalls::timed(f, |_| if unmap { vmcalls::Vm::Unmap } else { vmcalls::Vm::Map })
}
/// The runtime's memory-map calls other than mapping a view into a
/// placeholder and taking one away ([`mapping_call`]).
#[derive(Clone, Copy)]
pub enum MappingCall {
    /// Splitting a placeholder around a range before mapping a view there,
    /// or joining the placeholders a range lies over.
    Split,
}
/// For the runtime's other memory-map calls: `f`, a call of kind `kind`,
/// timed with our own memory-map calls in diagnostics builds; `ok` says
/// whether it did what it was asked (a split that failed is counted apart).
pub fn mapping_call_of<T>(kind: MappingCall, f: impl FnOnce() -> T, ok: impl FnOnce(&T) -> bool) -> T {
    let _zone = match kind {
        MappingCall::Split => larp_tracy::zone!("title memory: split a placeholder"),
    };
    vmcalls::timed(f, |r| match kind {
        MappingCall::Split if ok(r) => vmcalls::Vm::Split,
        MappingCall::Split => vmcalls::Vm::SplitFailed,
    })
}
/// Diagnostics, for the runtime's changes of mapping: counts `n` under
/// `what` (0 scattered mappings, 1 their pages, 2 their runs of addresses
/// that follow one another, 3 pages mapped where they are shown already,
/// 4 placeholder splits not made as the range was known to be one
/// placeholder, 5 of those mappings failing all the same).
pub fn mapping_note(what: usize, n: u64) {
    #[cfg(feature = "diagnostics")]
    vmcalls::mapping_note(what, n);
    #[cfg(not(feature = "diagnostics"))]
    let _ = (what, n);
}
/// Where a change of title memory's mapping comes from ([`mapping_change`]).
#[derive(Clone, Copy)]
pub enum MappingOrigin {
    /// `XMemMapPhysicalPages` called by `XMemMapPhysicalPagesScatter`, page
    /// by page.
    Scatter,
    /// `XMemMapPhysicalPages` called by the title, returning to `at`; the
    /// title's image is at `image` (0 unknown).
    Title { at: usize, image: usize },
}
/// Diagnostics: one change of title memory's mapping from `origin`, mapping
/// (`map`) or clearing `pages` pages.
pub fn mapping_change(origin: MappingOrigin, map: bool, pages: u64) {
    #[cfg(feature = "diagnostics")]
    vmcalls::mapping_change(origin, map, pages);
    #[cfg(not(feature = "diagnostics"))]
    let _ = (origin, map, pages);
}
pub use watch::{
    ViewShort, kernel_write_begins, kernel_wrote, title_memory_reading, title_memory_remapped,
    title_memory_remapping,
    title_memory_view_again, title_memory_view_call, title_memory_view_cut, title_memory_view_short,
};
