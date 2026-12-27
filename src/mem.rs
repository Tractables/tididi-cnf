//! Process-wide jemalloc allocator and heap accounting.
//!
//! Two readings, both process-wide and refreshed by an `epoch.advance()`
//! first. `mapped_bytes` (`stats.mapped + stats.retained`) is the address
//! space that `RLIMIT_AS`, lowered for a run by its memory limit, charges; the
//! recovery log reads it. `in_use_bytes` leaves out the pages held for reuse,
//! which a purge returns; the library's memory hook reads it. [`HeapStats`]
//! has both, and `stats.allocated`, the live working set. The
//! per-thread `thread.allocated` counters are not used: a buffer allocated on
//! one thread and freed on another inflates the first thread's net figure
//! without bound.
//!
//! A read is costly, nearly all of it in `epoch.advance`: the library reads
//! the room when it prices a conjunction level or grows a buffer, never per
//! node.
//!
//! The global allocator is jemalloc behind [`PurgeOnRefusal`], which returns
//! the held pages and asks once more when the kernel refuses a mapping, and
//! asks for huge pages under large blocks ([`advise_huge_pages`]).
//! Nothing may panic inside `GlobalAlloc::alloc`: `__rust_alloc` is
//! `#[rustc_nounwind]`. A refused allocation panics at its call site through
//! Rust's default handler instead, which is what lets the model count's
//! recovery (`stage/mc/recovery.rs`) catch it.

use tikv_jemalloc_ctl::{epoch, epoch_mib, raw, stats};
use tikv_jemalloc_ctl::stats::{allocated_mib, mapped_mib, retained_mib};

use std::alloc::GlobalAlloc;
use std::cell::Cell;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::MIB;

/// jemalloc's `MALLCTL_ARENAS_ALL` sentinel, as `<jemalloc/jemalloc_macros.h>`
/// defines it: used as the arena index of an `arena.<i>.purge` mallctl write,
/// it applies the purge to every initialized arena.
const MALLCTL_ARENAS_ALL: usize = 4096;

thread_local! {
    static EPOCH_HANDLE: Cell<Option<epoch_mib>> = const { Cell::new(None) };
    static ALLOC_HANDLE: Cell<Option<allocated_mib>> = const { Cell::new(None) };
    static MAPPED_HANDLE: Cell<Option<mapped_mib>> = const { Cell::new(None) };
    static RETAINED_HANDLE: Cell<Option<retained_mib>> = const { Cell::new(None) };
    static DIRTY_MIB: Cell<Option<[usize; 4]>> = const { Cell::new(None) };
    static MUZZY_MIB: Cell<Option<[usize; 4]>> = const { Cell::new(None) };
    static PAGE_BYTES: Cell<Option<u64>> = const { Cell::new(None) };
    static LAST_IN_USE: Cell<Option<u64>> = const { Cell::new(None) };
}

#[global_allocator]
static ALLOC: PurgeOnRefusal = PurgeOnRefusal(tikv_jemallocator::Jemalloc);

/// jemalloc, which on a refused request returns the pages it holds
/// ([`purge_all_arenas`]) and asks once more. The kernel refusing a mapping
/// under `RLIMIT_AS` is the one event that needs the held pages back, so
/// nothing polls the footprint.
pub(crate) struct PurgeOnRefusal(tikv_jemallocator::Jemalloc);

/// The request again, after a purge: the slow path of [`PurgeOnRefusal`].
/// Neither the purge nor this allocates or panics.
#[cold]
#[inline(never)]
fn after_purge(again: impl FnOnce() -> *mut u8) -> *mut u8 {
    let _ = purge_all_arenas();
    again()
}

// Safety: every method forwards to jemalloc's with the caller's arguments; a
// null from it is followed by a purge and the same call once more, which is
// what a caller of a refused request would see from jemalloc alone, or a
// valid allocation.
unsafe impl GlobalAlloc for PurgeOnRefusal {
    #[inline]
    unsafe fn alloc(&self, layout: std::alloc::Layout) -> *mut u8 {
        let mut p = unsafe { self.0.alloc(layout) };
        if p.is_null() { p = after_purge(|| unsafe { self.0.alloc(layout) }) }
        if layout.size() >= HUGE_PAGE && !p.is_null() { advise_huge_pages(p, layout.size()) }
        p
    }

    #[inline]
    unsafe fn alloc_zeroed(&self, layout: std::alloc::Layout) -> *mut u8 {
        let mut p = unsafe { self.0.alloc_zeroed(layout) };
        if p.is_null() { p = after_purge(|| unsafe { self.0.alloc_zeroed(layout) }) }
        if layout.size() >= HUGE_PAGE && !p.is_null() { advise_huge_pages(p, layout.size()) }
        p
    }

    #[inline]
    unsafe fn dealloc(&self, ptr: *mut u8, layout: std::alloc::Layout) {
        unsafe { self.0.dealloc(ptr, layout) }
    }

    #[inline]
    unsafe fn realloc(&self, ptr: *mut u8, layout: std::alloc::Layout, new_size: usize) -> *mut u8 {
        let grows_large = new_size >= HUGE_PAGE && new_size > layout.size();
        let grow = || unsafe {
            if grows_large { self.grow_large(ptr, layout, new_size) } else { self.0.realloc(ptr, layout, new_size) }
        };
        let p = grow();
        if p.is_null() { after_purge(grow) } else { p }
    }
}

impl PurgeOnRefusal {
    /// `realloc` to a larger block of at least [`HUGE_PAGE`] bytes. jemalloc's
    /// own would copy into a new block, faulting it in, before the block could
    /// be advised.
    ///
    /// # Safety
    /// As for [`GlobalAlloc::realloc`].
    unsafe fn grow_large(&self, ptr: *mut u8, layout: std::alloc::Layout, new_size: usize) -> *mut u8 {
        // Safety: `ptr` is a live block of `layout`, which `xallocx` grows in
        // place or leaves as it is; the new block is disjoint from it and
        // holds more than `layout.size()` bytes.
        unsafe {
            let flags = tikv_jemalloc_sys::MALLOCX_ALIGN(layout.align());
            if tikv_jemalloc_sys::xallocx(ptr.cast(), new_size, 0, flags) >= new_size {
                advise_huge_pages(ptr, new_size);
                return ptr;
            }
            let p = self.0.alloc(std::alloc::Layout::from_size_align_unchecked(new_size, layout.align()));
            if !p.is_null() {
                advise_huge_pages(p, new_size);
                std::ptr::copy_nonoverlapping(ptr, p, layout.size());
                self.0.dealloc(ptr, layout);
            }
            p
        }
    }
}

/// The size of a transparent huge page on x86-64, and of the smallest block
/// that asks for them.
const HUGE_PAGE: usize = 2 << 20;

/// Whether large blocks still ask for huge pages; cleared for good by
/// [`advise_huge_pages`].
static HUGE_PAGES: AtomicBool = AtomicBool::new(true);

/// Ask for huge pages under the block of `size` bytes at `p`, which the
/// kernel then faults in 2 MiB at a time where it would take 4 KiB. Only large
/// blocks ask: under every mapping (jemalloc's `thp:always`), huge pages also
/// fill the parts of small blocks that nothing writes, which raises the peak.
///
/// With free memory fragmented, such a fault first compacts memory, and may
/// still end with a small page. So no block asks after [`kernel_stalls`].
///
/// Neither allocates nor panics.
#[cfg(target_os = "linux")]
#[cold]
#[inline(never)]
fn advise_huge_pages(p: *mut u8, size: usize) {
    if !HUGE_PAGES.load(Ordering::Relaxed) {
        return;
    }
    // Safety: a zeroed `rusage` is valid, and `getrusage` writes no more than
    // the one it is given.
    let usage = unsafe {
        let mut usage: libc::rusage = std::mem::zeroed();
        libc::getrusage(libc::RUSAGE_SELF, &mut usage);
        usage
    };
    let micros = |t: libc::timeval| t.tv_sec as u64 * 1_000_000 + t.tv_usec as u64;
    if kernel_stalls(micros(usage.ru_stime), micros(usage.ru_utime), usage.ru_maxrss as u64) {
        HUGE_PAGES.store(false, Ordering::Relaxed);
        return;
    }
    // Safety: the advice leaves the contents as they are. It covers the block
    // and the rest of its first and last pages, which belong to its extent. A
    // kernel without huge pages refuses it, which changes nothing.
    unsafe {
        let page = libc::sysconf(libc::_SC_PAGESIZE) as usize;
        let start = p as usize & !(page - 1);
        libc::madvise(start as *mut libc::c_void, p as usize + size - start, libc::MADV_HUGEPAGE);
    }
}

/// Huge pages on request are Linux's.
#[cfg(not(target_os = "linux"))]
fn advise_huge_pages(_: *mut u8, _: usize) {}

/// Whether a process with these figures (its system and user time in
/// microseconds, its peak resident size in KiB) loses time to compaction: the
/// kernel has had a tenth of a second, a quarter of the processor time, and
/// half a nanosecond for each byte resident, where filling huge pages takes it
/// a tenth to a quarter of one. The share alone would hold while a process
/// first fills its memory, and the time a byte alone in one that maps and
/// unmaps small blocks all along.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn kernel_stalls(system: u64, user: u64, peak_kib: u64) -> bool {
    system > 100_000 && system > user / 3 && system > peak_kib / 2
}

/// jemalloc startup config: `retain:false`, and freed pages kept for reuse.
///
/// **`retain:false`**: freed chunks are munmap'd instead of parked in the
/// retained pool. Under `ulimit -v` (set by `--mem-limit-mb`, or by whatever
/// starts the process), retained chunks count against VSZ but cannot be
/// reused for fresh allocations that exceed jemalloc's per-arena
/// fragmentation pattern. Without this, a failed compile's freed memory stays
/// in the address-space budget until process exit, leaving the recovery
/// cascade no room for its cofactors.
///
/// **`dirty_decay_ms:-1,muzzy_decay_ms:-1`**: never purge on a timer; keep
/// freed pages in the arena for reuse. The apply/contract cycle frees and
/// reallocates level-sized buffers constantly, and pages handed back to the
/// OS are faulted in again. The held pages count against `RLIMIT_AS`, so the
/// library reads its room through [`in_use_bytes`], which leaves them out,
/// and [`PurgeOnRefusal`] returns them when the kernel refuses a mapping.
#[allow(non_upper_case_globals)]
#[unsafe(export_name = "_rjem_malloc_conf")]
// Safety: jemalloc reads `malloc_conf` as a thin `const char *` (a `&[u8]`
// slice is a fat pointer and would mis-link). The union reinterprets a
// reference to the first byte of a null-terminated byte-string literal as
// `*const libc::c_char`; both are pointer-sized with identical
// representation, and the literal has static lifetime. This is the idiom
// from the `background_thread_enabled` test in tikv-jemallocator's own
// suite.
pub(crate) static malloc_conf: Option<&'static libc::c_char> = Some(unsafe {
    union U { x: &'static u8, y: &'static libc::c_char }
    U { x: &b"retain:false,dirty_decay_ms:-1,muzzy_decay_ms:-1\0"[0] }.y
});

/// The share of the address-space limit at which a plain compile past its
/// retry cut stops there ([`footprint_near_limit`]).
const RETRY_CUT_FOOTPRINT: f64 = 0.60;

/// Whether [`mapped_bytes`], held pages included, has reached
/// [`RETRY_CUT_FOOTPRINT`] of the address-space limit; `false` with no
/// limit. A plain compile past its
/// retry cut stops there once this holds, leaving the retry the time after
/// it.
pub(crate) fn footprint_near_limit() -> bool {
    rlimit_as_bytes().is_some_and(|limit| mapped_bytes() as f64 >= limit as f64 * RETRY_CUT_FOOTPRINT)
}

/// Force jemalloc to purge all unused dirty pages from every initialized
/// arena. Issues `arena.<MALLCTL_ARENAS_ALL>.purge` via `mallctl`.
///
/// Used after a compile panics and between recovery cofactors, so the next
/// compile starts with the freed pages returned to the OS rather than held
/// as dirty pages under the address-space cap.
///
/// Best-effort: returns `Ok(())` on success, `Err(_)` if mallctl fails
/// (e.g. jemalloc not initialized yet). Callers should ignore the error
/// — failure to purge is a missed optimization, not a correctness bug.
pub(crate) fn purge_all_arenas() -> Result<(), libc::c_int> {
    let mut mib = [0usize; 3];
    raw::name_to_mib(b"arena.0.purge\0", &mut mib).map_err(|_| libc::ENOENT)?;
    mib[1] = MALLCTL_ARENAS_ALL;
    // `arena.<i>.purge` is a void control: jemalloc requires
    // `(newp == NULL) == (newlen == 0)`, so it must be invoked with all
    // pointers null. `raw::write_mib::<()>(&mib, ())` does not do that —
    // `&mut ()` is a non-null dangling pointer with `newlen == 0`, which
    // jemalloc rejects with `EINVAL` ("attempt to write void value").
    // Safety: `mib` is a well-formed MIB from `name_to_mib` with the
    // documented `MALLCTL_ARENAS_ALL` index substituted; all-null old/new
    // pointers are the documented invocation for void controls.
    let rc = unsafe {
        tikv_jemalloc_sys::mallctlbymib(
            mib.as_ptr(),
            mib.len(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            0,
        )
    };
    if rc != 0 {
        return Err(rc);
    }
    Ok(())
}

/// The thread's cached jemalloc MIB, looked up by name on first use.
#[inline]
fn cached_mib<T: Copy + 'static>(
    cell: &'static std::thread::LocalKey<Cell<Option<T>>>,
    lookup: impl FnOnce() -> T,
) -> T {
    cell.with(|c| {
        c.get().unwrap_or_else(|| {
            let m = lookup();
            c.set(Some(m));
            m
        })
    })
}

fn epoch_handle() -> epoch_mib {
    cached_mib(&EPOCH_HANDLE, || epoch::mib().expect("jemalloc epoch mib"))
}

fn alloc_handle() -> allocated_mib {
    cached_mib(&ALLOC_HANDLE, || stats::allocated::mib().expect("jemalloc stats.allocated mib"))
}

fn mapped_handle() -> mapped_mib {
    cached_mib(&MAPPED_HANDLE, || stats::mapped::mib().expect("jemalloc stats.mapped mib"))
}

fn retained_handle() -> retained_mib {
    cached_mib(&RETAINED_HANDLE, || stats::retained::mib().expect("jemalloc stats.retained mib"))
}

/// Total bytes of virtual address space jemalloc has obtained from the OS,
/// computed as `stats.mapped + stats.retained`. This approximates the
/// kernel-side `VmSize` for our process — modulo the binary text, thread
/// stacks, and any non-jemalloc mmap'd regions, all small beside it. It's the
/// figure that `RLIMIT_AS` actually charges against.
///
/// **Why mapped + retained, not just mapped.** `stats.mapped` alone can read
/// well under the limit at the moment the OS refuses a multi-GiB allocation.
/// jemalloc's mapped counter covers extents in *active* use; retained extents
/// (decommitted via `madvise(MADV_DONTNEED)` and held for reuse) are tracked
/// separately, even though they still occupy address space and count against
/// RLIMIT_AS.
/// Their sum reproduces VmSize closely enough for the budget check.
#[inline]
fn read_mapped_retained() -> (u64, u64) {
    let _ = epoch_handle().advance();
    let m = mapped_handle().read().unwrap_or(0) as u64;
    let r = retained_handle().read().unwrap_or(0) as u64;
    (m, r)
}

#[inline]
pub(crate) fn mapped_bytes() -> u64 {
    let (m, r) = read_mapped_retained();
    m.saturating_add(r)
}

/// The address space less the pages held for reuse: what a purge would
/// leave of [`mapped_bytes`]. The library's memory hook reads it, so the room
/// it sees does not depend on when the pages go back. Each reading is kept
/// for [`last_in_use_bytes`].
pub(crate) fn in_use_bytes() -> u64 {
    let (m, r) = read_mapped_retained();
    let in_use = m.saturating_add(r).saturating_sub(held_since_advance());
    LAST_IN_USE.set(Some(in_use));
    in_use
}

/// The last [`in_use_bytes`] reading on this thread, `None` before the first.
/// A refused apply read its room just before it was refused, while its
/// buffers were still allocated; the unwind frees them, so a reading taken
/// after it shows little in use.
pub(crate) fn last_in_use_bytes() -> Option<u64> {
    LAST_IN_USE.get()
}

/// The MIB of `stats.arenas.<i>.<name>` with `i` the merged figure of every
/// arena.
fn all_arenas_mib(name: &[u8]) -> [usize; 4] {
    let mut mib = [0usize; 4];
    raw::name_to_mib(name, &mut mib).expect("jemalloc stats.arenas mib");
    mib[2] = MALLCTL_ARENAS_ALL;
    mib
}

/// Bytes in the dirty and muzzy pages of every arena, as of the last epoch
/// advance: pages freed and kept for reuse, which a purge returns to the
/// system.
fn held_since_advance() -> u64 {
    let pages = |cell: &'static std::thread::LocalKey<Cell<Option<[usize; 4]>>>, name: &[u8]| {
        let mib = cached_mib(cell, || all_arenas_mib(name));
        // Safety: a well-formed MIB of a documented read-only `size_t`
        // control.
        unsafe { raw::read_mib::<usize>(&mib) }.unwrap_or(0) as u64
    };
    let page = cached_mib(&PAGE_BYTES, || {
        // Safety: `arenas.page` is a documented read-only `size_t` control.
        unsafe { raw::read::<usize>(b"arenas.page\0") }.map_or(4096, |p| p as u64)
    });
    let dirty = pages(&DIRTY_MIB, b"stats.arenas.0.pdirty\0");
    let muzzy = pages(&MUZZY_MIB, b"stats.arenas.0.pmuzzy\0");
    dirty.saturating_add(muzzy).saturating_mul(page)
}

/// jemalloc's process-wide counters from one epoch advance: the two parts
/// [`mapped_bytes`] sums, the pages held for reuse within them, and the live
/// allocation. The recovery log prints them around a purge, and a refused
/// apply's stop line prints [`HeapStats::in_use`] and `held`.
/// Diagnostic only; budget checks use [`mapped_bytes`].
#[derive(Clone, Copy)]
pub(crate) struct HeapStats {
    /// `stats.allocated`: bytes in live allocations.
    pub(crate) allocated: u64,
    /// `stats.mapped`: bytes in extents in active use.
    pub(crate) mapped: u64,
    /// `stats.retained`: bytes held for reuse, still in the address space.
    pub(crate) retained: u64,
    /// The dirty and muzzy pages of every arena, in bytes: freed, kept for
    /// reuse within `mapped`, and returned by a purge.
    pub(crate) held: u64,
}

impl HeapStats {
    /// Advance the epoch and read the three counters.
    pub(crate) fn read() -> Self {
        let (mapped, retained) = read_mapped_retained();
        HeapStats {
            allocated: alloc_handle().read().unwrap_or(0) as u64,
            mapped,
            retained,
            held: held_since_advance(),
        }
    }

    /// The address space less the held pages: what a purge would leave of
    /// [`mapped_bytes`].
    pub(crate) fn in_use(&self) -> u64 {
        self.mapped.saturating_add(self.retained).saturating_sub(self.held)
    }
}

/// Current address-space limit (`RLIMIT_AS`), in bytes, or `None` when
/// unlimited or unreadable; callers treat both as no cap. A run's memory
/// limit lowers it while the run lasts ([`limit_address_space`]); competition
/// runs inherit whatever the contest runner imposes.
pub(crate) fn rlimit_as_bytes() -> Option<u64> {
    let rl = getrlimit_as()?;
    (rl.rlim_cur != libc::RLIM_INFINITY).then_some(rl.rlim_cur)
}

/// The current `RLIMIT_AS` soft and hard limits, or `None` when `getrlimit`
/// fails.
fn getrlimit_as() -> Option<libc::rlimit> {
    let mut rl = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
    // Safety: `rl` is a valid, properly aligned `libc::rlimit` on the
    // stack. `getrlimit` is a standard POSIX syscall that writes into
    // the struct on success and leaves it unchanged on failure; passing
    // a mutable reference satisfies the C API contract.
    (unsafe { libc::getrlimit(libc::RLIMIT_AS, &mut rl) } == 0).then_some(rl)
}

/// A run's memory limit, held for as long as the run lasts: dropping it puts
/// back the `RLIMIT_AS` the run found, so the process that made the run keeps
/// its own limit afterwards.
pub(crate) struct AddressSpaceLimit {
    /// The limits to restore; `None` when the run set none.
    previous: Option<libc::rlimit>,
}

impl Drop for AddressSpaceLimit {
    fn drop(&mut self) {
        if let Some(previous) = &self.previous {
            // Safety: `previous` is the `libc::rlimit` `getrlimit` returned,
            // so `rlim_cur <= rlim_max`; the run lowered only the soft limit,
            // which a process may raise again up to the hard limit. A failure
            // leaves the run's lower limit in place, which is safe.
            unsafe { libc::setrlimit(libc::RLIMIT_AS, previous) };
        }
    }
}

/// Apply a run's memory limit of `mb` MiB until the returned guard drops:
/// lower `RLIMIT_AS` to it through [`set_rlimit_as_bytes`], and warn when that
/// fails, since the memory-adaptive machinery then stays inert. `0` leaves the
/// limit unchanged.
pub(crate) fn limit_address_space(mb: u64) -> Result<AddressSpaceLimit, crate::Error> {
    if mb == 0 {
        return Ok(AddressSpaceLimit { previous: None });
    }
    let previous = getrlimit_as();
    if !set_rlimit_as_bytes(mb.saturating_mul(MIB)) {
        eprintln!(
            "warning: memory limit of {} MiB: could not lower RLIMIT_AS (setrlimit \
             failed); memory-adaptive machinery may stay inert",
            mb
        );
    }
    Ok(AddressSpaceLimit { previous })
}

/// Lower this process's `RLIMIT_AS` (address-space) soft limit to `limit` bytes.
///
/// This is the run's own equivalent of `ulimit -v`. Its purpose is to make a
/// memory ceiling *visible* to the solver's memory-adaptive machinery, all of
/// which keys off [`rlimit_as_bytes`] (a `getrlimit` syscall): the plain
/// compile's retry cut ([`footprint_near_limit`]), the library's growth-mode headroom check
/// (installed as a memory hook in `driver::solve_on`), and the bail projection
/// in `stage/mc/recovery.rs`. Under a cgroup memory limit the real cap is
/// enforced out-of-band and is *invisible* to `getrlimit`, so without this
/// call those mechanisms stay inert and a bloating compile drives the whole
/// process into an OOM-kill instead of Shannon-splitting. Mirroring the cgroup
/// value here arms them.
///
/// Semantics: **only ever lowers** the soft limit, never raises it — a process
/// may always lower its own soft limit unprivileged, but cannot raise it above
/// the hard limit. So this can never relax a tighter limit the OS/cgroup
/// already imposes; the worst case is a no-op. Returns `true` if the limit is
/// now at or below `limit` (including the no-op case); `false` when
/// `getrlimit` or `setrlimit` fails. `limit` is nonzero, since zero would
/// forbid all allocation: [`limit_address_space`] makes no call for a limit
/// of 0.
fn set_rlimit_as_bytes(limit: u64) -> bool {
    let Some(mut rl) = getrlimit_as() else {
        return false;
    };
    let inf = libc::RLIM_INFINITY as u128;
    match rlimit_as_new_soft(rl.rlim_cur as u128, rl.rlim_max as u128, limit as u128, inf) {
        // Already at or below target (a tighter OS/cgroup-imposed soft limit).
        None => true,
        Some(new_cur) => {
            rl.rlim_cur = new_cur as libc::rlim_t;
            // Safety: `rl` is a valid, properly aligned `libc::rlimit` with
            // `rlim_cur <= rlim_max`; `setrlimit` is a standard POSIX syscall.
            unsafe { libc::setrlimit(libc::RLIMIT_AS, &rl) == 0 }
        }
    }
}

/// Pure decision for [`set_rlimit_as_bytes`] (factored out so it is unit-testable
/// without mutating the process-global RLIMIT_AS, which would be unsafe under the
/// parallel test harness). Given the current soft (`cur`) / hard (`max`) limits
/// and a `target`, returns the new soft limit to install, or `None` if no change
/// is needed. **Only ever lowers** the soft limit, and never above the hard
/// limit. `inf` is the platform's `RLIM_INFINITY` sentinel. Widened to `u128` so
/// the sentinel and large byte counts compare without wraparound on any platform.
fn rlimit_as_new_soft(cur: u128, max: u128, target: u128, inf: u128) -> Option<u128> {
    // Soft limit already finite and at/below target — nothing to do.
    if cur != inf && cur <= target {
        return None;
    }
    // Never set the soft limit above the hard limit (kernel rejects it; we can't
    // raise the hard limit unprivileged anyway). When the hard limit is finite
    // and below target, clamp to it.
    let new_cur = if max != inf && max < target { max } else { target };
    Some(new_cur)
}

#[cfg(test)]
#[path = "tests/mem.rs"]
mod tests;
