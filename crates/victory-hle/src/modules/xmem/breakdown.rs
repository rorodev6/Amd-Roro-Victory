//! `VICTORY_XMEM_BREAKDOWN=1` (off by default): where the title's memory
//! is, by what it asked for it as, logged every `VICTORY_XMEM_BREAKDOWN_S`
//! seconds (30) until `VICTORY_XMEM_BREAKDOWN_UNTIL_S` seconds (180) after
//! the first frame of the world (`victory_gpu::world_seconds`), then once
//! more and no longer. A diagnostic: it changes nothing the title gets.
//!
//! Three sources, each a row per what was asked:
//! - `XMemVirtualAlloc`: by its XMem flags, its protection (the console's,
//!   with its write-combining and GPU bits) and the page size of its kind;
//!   bytes reserved and committed, live (the title's `VirtualFree` takes
//!   them off).
//! - `XMemAllocatePhysicalPages`: by its XMem flags; bytes asked for, live
//!   (`XMemFreePhysicalPages` takes them off), and what of them the host has
//!   committed so far (each allocation is a section whose pages commit when
//!   first shown or written: [`super::Section`]).
//! - `XMemAllocDefault` (what middleware calls without the title's hooks):
//!   by allocator id and memory type of its attributes.
//!
//! Then the same bytes by bandwidth class (`XMEM_STD_BW_*` against
//! `XMEM_GPU_OPTBW_*`, or none) and by processor (`XMEM_CPU` against
//! `XMEM_GRAPHICS`), and what the process holds beside them (private commit,
//! working set, the card's memory and the PC's memory shared with the card),
//! so that the rest, the layer's own copies and heaps, stands out.
//!
//! shortcut: a commit or decommit inside a region is counted against the
//! region as a whole (committing the same range twice is not told apart
//! from committing two ranges); the title commits its regions whole, so the
//! live numbers hold for it.

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex, Weak};
use std::time::{Duration, Instant};

use super::{FRAMES, PAGE, PAGES_2M, PAGES_64K, Section};

const MB: u64 = 1 << 20;
const MEM_COMMIT: u32 = 0x1000;
const MEM_DECOMMIT: u32 = 0x4000;
const MEM_RELEASE: u32 = 0x8000;
/// `MEM_COALESCE_PLACEHOLDERS`, `MEM_PRESERVE_PLACEHOLDER`: placeholders
/// split or joined, nothing freed.
const PLACEHOLDER_OPS: u32 = 0x1 | 0x2;

/// Whether the breakdown is kept (`VICTORY_XMEM_BREAKDOWN=1`).
pub(super) fn on() -> bool {
    static ON: LazyLock<bool> = LazyLock::new(|| std::env::var_os("VICTORY_XMEM_BREAKDOWN").is_some_and(|v| v == "1"));
    *ON
}

fn seconds(name: &str, default: u64) -> Duration {
    Duration::from_secs(std::env::var(name).ok().and_then(|v| v.trim().parse().ok()).filter(|&s| s > 0).unwrap_or(default))
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Debug)]
enum Source {
    Virtual,
    Physical,
    Heap,
}

/// What a row is of: where it was asked, the XMem flags (for the heap: the
/// allocator id << 8 | memory type), the protection, and the page size.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Debug)]
struct Key {
    source: Source,
    flags: u64,
    protect: u32,
    page: Page,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Debug)]
enum Page {
    K4,
    K64,
    M2,
}

impl Page {
    fn of(kind: u32) -> Page {
        if kind & PAGES_64K == PAGES_64K {
            Page::K64
        } else if kind & PAGES_2M != 0 {
            Page::M2
        } else {
            Page::K4
        }
    }

    fn name(self) -> &'static str {
        match self {
            Page::K4 => "4K",
            Page::K64 => "64K",
            Page::M2 => "2M",
        }
    }
}

#[derive(Default, Clone, Copy, Debug, PartialEq)]
struct Tally {
    calls: u64,
    reserved: u64,
    committed: u64,
    peak: u64,
}

impl Tally {
    fn commit(&mut self, bytes: u64) {
        self.committed += bytes;
        self.peak = self.peak.max(self.committed);
    }
}

struct Region {
    len: usize,
    key: Key,
    committed: usize,
}

#[derive(Default)]
struct State {
    tallies: HashMap<Key, Tally>,
    /// `XMemVirtualAlloc` regions by base.
    regions: BTreeMap<usize, Region>,
    /// Physical page numbers and the row of their allocation.
    pages: HashMap<usize, Key>,
    /// The sections behind physical allocations, for what the host committed.
    sections: Vec<(Weak<Section>, Key)>,
}

impl State {
    fn virtual_alloc(&mut self, asked_base: usize, at: usize, size: usize, kind: u32, flags: u64, protect: u32) {
        let committing = kind & MEM_COMMIT != 0;
        let inside = (asked_base != 0)
            .then(|| self.regions.range_mut(..=at).next_back())
            .flatten()
            .filter(|(start, r)| at < **start + r.len);
        if let Some((_, region)) = inside {
            if committing {
                let more = size.min(region.len - region.committed);
                region.committed += more;
                self.tallies.entry(region.key).or_default().commit(more as u64);
            }
            return;
        }
        let key = Key { source: Source::Virtual, flags, protect, page: Page::of(kind) };
        let tally = self.tallies.entry(key).or_default();
        tally.calls += 1;
        tally.reserved += size as u64;
        let committed = if committing { size } else { 0 };
        tally.commit(committed as u64);
        self.regions.insert(at, Region { len: size, key, committed });
    }

    fn virtual_free(&mut self, at: usize, size: usize, kind: u32) {
        if kind & PLACEHOLDER_OPS != 0 {
            return;
        }
        if kind & MEM_RELEASE != 0 {
            if let Some(region) = self.regions.remove(&at) {
                let tally = self.tallies.entry(region.key).or_default();
                tally.reserved = tally.reserved.saturating_sub(region.len as u64);
                tally.committed = tally.committed.saturating_sub(region.committed as u64);
            }
        } else if kind & MEM_DECOMMIT != 0
            && let Some((_, region)) = self.regions.range_mut(..=at).next_back().filter(|(start, r)| at < **start + r.len)
        {
            let less = if size == 0 { region.committed } else { size.min(region.committed) };
            region.committed -= less;
            let tally = self.tallies.entry(region.key).or_default();
            tally.committed = tally.committed.saturating_sub(less as u64);
        }
    }

    fn physical_alloc(&mut self, flags: u64, first: usize, n: usize, section: Option<&Arc<Section>>) {
        let key = Key { source: Source::Physical, flags, protect: 0, page: Page::K64 };
        let tally = self.tallies.entry(key).or_default();
        tally.calls += 1;
        tally.reserved += (n * PAGE) as u64;
        for index in 0..n {
            self.pages.insert(first + index * FRAMES, key);
        }
        if let Some(section) = section {
            self.sections.push((Arc::downgrade(section), key));
        }
    }

    fn physical_free(&mut self, numbers: &[usize]) {
        for number in numbers {
            if let Some(key) = self.pages.remove(number) {
                let tally = self.tallies.entry(key).or_default();
                tally.reserved = tally.reserved.saturating_sub(PAGE as u64);
            }
        }
    }

    fn heap(&mut self, bytes: usize, attributes: u64, allocated: bool) {
        let allocator = attributes >> 16 & 0xff;
        let memory_type = attributes >> 29 & 0xf;
        let key = Key { source: Source::Heap, flags: allocator << 8 | memory_type, protect: 0, page: Page::K4 };
        let tally = self.tallies.entry(key).or_default();
        if allocated {
            tally.calls += 1;
            tally.reserved += bytes as u64;
            tally.commit(bytes as u64);
        } else {
            tally.reserved = tally.reserved.saturating_sub(bytes as u64);
            tally.committed = tally.committed.saturating_sub(bytes as u64);
        }
    }

    /// The physical rows' committed bytes: what the host committed of
    /// their sections (sections no longer alive are let go).
    fn host_committed(&mut self) {
        let mut by_key: HashMap<Key, u64> = HashMap::new();
        self.sections.retain(|(section, key)| {
            let Some(section) = section.upgrade() else {
                return false;
            };
            let pages: u64 = section.committed.iter().map(|w| u64::from(w.load(Ordering::Relaxed).count_ones())).sum();
            *by_key.entry(*key).or_default() += pages * PAGE as u64;
            true
        });
        for (key, tally) in self.tallies.iter_mut().filter(|(k, _)| k.source == Source::Physical) {
            tally.committed = by_key.get(key).copied().unwrap_or(0);
            tally.peak = tally.peak.max(tally.committed);
        }
    }
}

static STATE: LazyLock<Mutex<State>> = LazyLock::new(Default::default);

fn state() -> std::sync::MutexGuard<'static, State> {
    start();
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

pub(super) fn virtual_alloc(asked_base: usize, at: usize, size: usize, kind: u32, flags: u64, protect: u32) {
    if on() && at != 0 {
        state().virtual_alloc(asked_base, at, size, kind, flags, protect);
    }
}

pub(super) fn virtual_free(at: usize, size: usize, kind: u32) {
    if on() {
        state().virtual_free(at, size, kind);
    }
}

pub(super) fn physical_alloc(flags: u64, first: usize, n: usize, section: &Arc<Section>) {
    if on() {
        state().physical_alloc(flags, first, n, Some(section));
    }
}

pub(super) fn physical_free(numbers: &[usize]) {
    if on() {
        state().physical_free(numbers);
    }
}

pub(super) fn heap(bytes: usize, attributes: u64, allocated: bool) {
    if on() {
        state().heap(bytes, attributes, allocated);
    }
}

/// The bandwidth class of XMem `flags` (bits 7-9).
fn bandwidth(flags: u64) -> &'static str {
    match flags & 0x380 {
        0 => "bandwidth unset",
        0x80 => "XMEM_STD_BW_REQ",
        0x180 => "XMEM_STD_BW_PREF",
        0x280 => "XMEM_GPU_OPTBW_REQ",
        0x380 => "XMEM_GPU_OPTBW_PREF",
        _ => "bandwidth bits unknown",
    }
}

/// Which processors XMem `flags` name (bits 0-2).
fn processor(flags: u64) -> &'static str {
    match flags & 7 {
        0 => "no processor",
        1 => "XMEM_CPU",
        3 => "XMEM_GRAPHICS",
        7 => "XMEM_GRAPHICS_32BIT_ADDRESS",
        _ => "processor bits unknown",
    }
}

/// XMem `flags` as their names.
fn flag_names(flags: u64) -> String {
    let mut names = vec![processor(flags).to_owned(), bandwidth(flags).to_owned()];
    for (bit, name) in [(0x10, "XMEM_TOOL"), (0x20, "XMEM_MAPPABLE"), (0x40, "XMEM_2MB_ALIGN")] {
        if flags & bit != 0 {
            names.push(name.to_owned());
        }
    }
    match flags >> 12 & 7 {
        0 => {}
        field => names.push(format!("XMEM_{}BIT_ADDRESS", 47 - field)),
    }
    names.join("|")
}

/// The console's protection as its names: the CPU's (winnt.h), then
/// `PAGE_GUARD`/`NOCACHE`/`WRITECOMBINE`, then the GPU's `PAGE_GRAPHICS_*`.
fn protect_names(protect: u32) -> String {
    let mut names: Vec<&str> = Vec::new();
    names.push(match protect & 0xff {
        0 => "0",
        0x01 => "PAGE_NOACCESS",
        0x02 => "PAGE_READONLY",
        0x04 => "PAGE_READWRITE",
        0x08 => "PAGE_WRITECOPY",
        0x10 => "PAGE_EXECUTE",
        0x20 => "PAGE_EXECUTE_READ",
        0x40 => "PAGE_EXECUTE_READWRITE",
        _ => "PAGE_?",
    });
    for (bit, name) in [
        (0x100, "PAGE_GUARD"),
        (0x200, "PAGE_NOCACHE"),
        (0x400, "PAGE_WRITECOMBINE"),
        (0x800, "PAGE_GRAPHICS_NOACCESS"),
        (0x1000, "PAGE_GRAPHICS_READONLY"),
        (0x2000, "PAGE_GRAPHICS_READWRITE"),
        (0x4000, "PAGE_GRAPHICS_EXECUTE"),
        (0x8000, "PAGE_GRAPHICS_EXECUTE_READ"),
        (0x10000, "PAGE_GRAPHICS_EXECUTE_READWRITE"),
        (0x20000, "PAGE_GRAPHICS_COHERENT"),
        (0x40000, "PAGE_GRAPHICS_NOCACHE"),
    ] {
        if protect & bit != 0 {
            names.push(name);
        }
    }
    names.join("|")
}

/// What the process holds beside the title's rows, in bytes.
#[derive(Default, Clone, Copy)]
struct Process {
    private: u64,
    working_set: u64,
    card: Option<(u64, u64)>,
}

fn process() -> Process {
    use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut c = PROCESS_MEMORY_COUNTERS { cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32, ..Default::default() };
    // SAFETY: our own process and a sized structure.
    unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.cb) };
    Process { private: c.PagefileUsage as u64, working_set: c.WorkingSetSize as u64, card: victory_gpu::video_memory_used() }
}

/// Committed memory of the process by kind, from a walk of its address
/// space (`VirtualQuery`): private memory in the title's `XMemVirtualAlloc`
/// regions, other private memory (the layer's: our heaps and copies, the
/// driver's) by the size of its allocation, views of sections (the title's
/// page pool among them; a page shown at two addresses is counted twice:
/// pagefile-backed sections are charged to the system, not to the process's
/// private commit) and images (executables and DLLs).
#[derive(Default, Clone, Debug, PartialEq)]
struct Walk {
    title_private: u64,
    other_private: [(u64, u64); 4],
    /// The other private memory by the protection of its runs: committed
    /// bytes and runs. (A D3D12 upload heap in the PC's memory is
    /// write-combined, a read-back heap and our own heaps are not.)
    other_by_protect: BTreeMap<u32, (u64, u64)>,
    /// The largest allocations of the other private memory: base, size
    /// (reserved), committed, the protection of the first committed run.
    largest: Vec<(usize, u64, u64, u32)>,
    mapped: u64,
    image: u64,
    millis: u64,
}

/// Allocation sizes [`Walk::other_private`] is told by: below 1 MiB, to
/// 64 MiB, to 1 GiB, from 1 GiB.
const SIZES: [&str; 4] = ["under 1 MB", "1-64 MB", "64 MB-1 GB", "1 GB and more"];

fn size_class(allocation: u64) -> usize {
    match allocation {
        0..0x10_0000 => 0,
        0x10_0000..0x400_0000 => 1,
        0x400_0000..0x4000_0000 => 2,
        _ => 3,
    }
}

/// Adds one committed run to `walk`: `base` of an allocation of
/// `allocation` bytes, `kind` the host's `MEM_PRIVATE`/`MEM_MAPPED`/`MEM_IMAGE`.
fn add_run(walk: &mut Walk, title: &BTreeMap<usize, Region>, at: usize, len: u64, base: usize, allocation: u64, kind: u32, protect: u32) {
    const MEM_PRIVATE: u32 = 0x2_0000;
    const MEM_MAPPED: u32 = 0x4_0000;
    match kind {
        MEM_PRIVATE => {
            let ours = title.range(..=at).next_back().is_some_and(|(start, r)| at < start + r.len);
            if ours {
                walk.title_private += len;
            } else {
                let slot = &mut walk.other_private[size_class(allocation)];
                slot.0 += len;
                if at == base {
                    slot.1 += 1;
                }
                let by = walk.other_by_protect.entry(protect).or_default();
                by.0 += len;
                by.1 += 1;
            }
        }
        MEM_MAPPED => walk.mapped += len,
        _ => walk.image += len,
    }
}

fn walk(title: &BTreeMap<usize, Region>) -> Walk {
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEMORY_BASIC_INFORMATION, VirtualQuery};
    let began = Instant::now();
    let mut out = Walk::default();
    // Allocation base -> its size, from its runs.
    let mut sizes: HashMap<usize, u64> = HashMap::new();
    let mut runs: Vec<(usize, u64, usize, u32, u32)> = Vec::new();
    let mut at = 0usize;
    loop {
        let mut m = MEMORY_BASIC_INFORMATION::default();
        // SAFETY: a query of our own address space into a sized structure.
        if unsafe { VirtualQuery(at as *const _, &mut m, size_of::<MEMORY_BASIC_INFORMATION>()) } == 0 {
            break;
        }
        let base = m.AllocationBase as usize;
        *sizes.entry(base).or_default() += m.RegionSize as u64;
        if m.State == MEM_COMMIT {
            runs.push((m.BaseAddress as usize, m.RegionSize as u64, base, m.Type, m.Protect));
        }
        let Some(next) = (m.BaseAddress as usize).checked_add(m.RegionSize) else {
            break;
        };
        at = next;
    }
    // Committed bytes and the first protection of each other private allocation.
    let mut others: HashMap<usize, (u64, u32)> = HashMap::new();
    for (run, len, base, kind, protect) in runs {
        let before = out.title_private;
        add_run(&mut out, title, run, len, base, sizes.get(&base).copied().unwrap_or(len), kind, protect);
        if kind == 0x2_0000 && out.title_private == before {
            let e = others.entry(base).or_insert((0, protect));
            e.0 += len;
        }
    }
    let mut largest: Vec<(usize, u64, u64, u32)> =
        others.into_iter().map(|(base, (committed, protect))| (base, sizes[&base], committed, protect)).collect();
    largest.sort_by(|a, b| b.2.cmp(&a.2).then(a.0.cmp(&b.0)));
    largest.truncate(12);
    out.largest = largest;
    out.millis = began.elapsed().as_millis() as u64;
    out
}

/// The lines of one breakdown: totals, the classes, then the rows by
/// committed bytes (the 24 largest; then reserved-only rows of 64 MB on).
fn lines(state: &State, when: &str, p: Process, w: Option<Walk>) -> Vec<String> {
    let mut rows: Vec<(&Key, &Tally)> = state.tallies.iter().filter(|(_, t)| t.reserved > 0 || t.committed > 0).collect();
    rows.sort_by(|a, b| (b.1.committed, b.1.reserved).cmp(&(a.1.committed, a.1.reserved)).then(a.0.cmp(b.0)));
    let sum = |f: &dyn Fn(&Key) -> bool| {
        rows.iter().filter(|(k, _)| f(k)).fold((0u64, 0u64), |(r, c), (_, t)| (r + t.reserved, c + t.committed))
    };
    let (virtual_r, virtual_c) = sum(&|k| k.source == Source::Virtual);
    let (physical_r, physical_c) = sum(&|k| k.source == Source::Physical);
    let (_, heap_c) = sum(&|k| k.source == Source::Heap);
    // What of the title's is the process's private memory: its committed
    // regions and the heap. Its physical pages are sections, charged to the
    // system and not to the process's private commit ([`Walk`]).
    let title = virtual_c + physical_c + heap_c;
    let title_private = virtual_c + heap_c;
    let card = p.card.map_or_else(|| "card not known".to_owned(), |(own, shared)| {
        format!("card {} MB, PC's memory shared with the card {} MB", own / MB, shared / MB)
    });
    let mut out = vec![format!(
        "xmem breakdown {when}: the title's committed memory {} MB (XMemVirtualAlloc {} MB committed of {} MB reserved; physical pages {} MB asked for, {} MB of it committed on the host; XMemAllocDefault {} MB); the process: private commit {} MB, working set {} MB, {card}; private commit beside the title's regions and heap: {} MB",
        title / MB,
        virtual_c / MB,
        virtual_r / MB,
        physical_r / MB,
        physical_c / MB,
        heap_c / MB,
        p.private / MB,
        p.working_set / MB,
        p.private.saturating_sub(title_private) / MB,
    )];
    if let Some(w) = &w {
        let others: Vec<String> = w
            .other_private
            .iter()
            .zip(SIZES)
            .filter(|((bytes, _), _)| *bytes > 0)
            .map(|((bytes, n), class)| format!("{} MB in {n} allocations {class}", bytes / MB))
            .collect();
        let other: u64 = w.other_private.iter().map(|o| o.0).sum();
        out.push(format!(
            "xmem breakdown {when}, the address space ({} ms): committed private memory {} MB, of it {} MB in the title's XMemVirtualAlloc regions and {} MB the layer's and the driver's ({}); views of sections {} MB (pages shown twice counted twice); images {} MB",
            w.millis,
            (w.title_private + other) / MB,
            w.title_private / MB,
            other / MB,
            others.join(", "),
            w.mapped / MB,
            w.image / MB,
        ));
        let by: Vec<String> = w
            .other_by_protect
            .iter()
            .filter(|(_, (bytes, _))| *bytes >= 16 * MB)
            .map(|(protect, (bytes, runs))| format!("{} MB in {runs} runs {protect:#x} ({})", bytes / MB, protect_names(*protect)))
            .collect();
        out.push(format!("xmem breakdown {when}, the layer's and the driver's private memory by protection: {}", by.join("; ")));
        let big: Vec<String> = w
            .largest
            .iter()
            .map(|(base, size, committed, protect)| format!("{base:#x} {} of {} MB {protect:#x}", committed / MB, size / MB))
            .collect();
        out.push(format!("xmem breakdown {when}, the layer's and the driver's largest private allocations (committed of reserved, protection): {}", big.join(", ")));
    }
    let classes = ["bandwidth unset", "XMEM_STD_BW_REQ", "XMEM_STD_BW_PREF", "XMEM_GPU_OPTBW_REQ", "XMEM_GPU_OPTBW_PREF"];
    let by_class: Vec<String> = classes
        .iter()
        .filter_map(|&class| {
            let (r, c) = sum(&|k| k.source != Source::Heap && bandwidth(k.flags) == class);
            (r > 0 || c > 0).then(|| format!("{class} {} MB committed of {} MB", c / MB, r / MB))
        })
        .collect();
    out.push(format!("xmem breakdown {when}, by bandwidth: {}", by_class.join("; ")));
    // Physical pages name no processor: the reservation they are mapped
    // into does (`XMEM_GRAPHICS|XMEM_MAPPABLE` or `XMEM_CPU|XMEM_MAPPABLE`).
    let (cpu_r, cpu_c) = sum(&|k| k.source != Source::Heap && k.flags & 3 == 1);
    let (gfx_r, gfx_c) = sum(&|k| k.source != Source::Heap && k.flags & 3 == 3);
    let (pp_r, pp_c) = sum(&|k| k.source != Source::Heap && k.flags & 3 == 0);
    let (wc_r, wc_c) = sum(&|k| k.source == Source::Virtual && k.protect & 0x400 != 0);
    out.push(format!(
        "xmem breakdown {when}, by processor: XMEM_GRAPHICS {} MB committed of {} MB, non-graphics (XMEM_CPU) {} MB committed of {} MB, no processor named (physical pages: their mapping's) {} MB committed of {} MB; of XMemVirtualAlloc's, PAGE_WRITECOMBINE {} MB committed of {} MB",
        gfx_c / MB, gfx_r / MB, cpu_c / MB, cpu_r / MB, pp_c / MB, pp_r / MB, wc_c / MB, wc_r / MB
    ));
    let shown = rows.iter().take(24).chain(rows.iter().skip(24).filter(|(_, t)| t.committed == 0 && t.reserved >= 64 * MB));
    for (key, t) in shown {
        let what = match key.source {
            Source::Virtual => format!(
                "XMemVirtualAlloc flags {:#x} ({}) protect {:#x} ({}) {} pages",
                key.flags, flag_names(key.flags), key.protect, protect_names(key.protect), key.page.name()
            ),
            Source::Physical => format!("XMemAllocatePhysicalPages flags {:#x} ({})", key.flags, flag_names(key.flags)),
            Source::Heap => format!("XMemAllocDefault allocator {} memory type {}", key.flags >> 8, key.flags & 0xff),
        };
        out.push(format!(
            "xmem breakdown {when}:   {what}: {} calls, {} MB reserved, {} MB committed (peak {} MB)",
            t.calls,
            t.reserved / MB,
            t.committed / MB,
            t.peak / MB
        ));
    }
    out
}

/// Starts the logging thread with the first event.
fn start() {
    static STARTED: AtomicBool = AtomicBool::new(false);
    if STARTED.swap(true, Ordering::Relaxed) {
        return;
    }
    let every = seconds("VICTORY_XMEM_BREAKDOWN_S", 30);
    let until = seconds("VICTORY_XMEM_BREAKDOWN_UNTIL_S", 180);
    let began = Instant::now();
    let _ = std::thread::Builder::new().name("victory xmem breakdown".into()).spawn(move || {
        tracing::info!(
            every = every.as_secs(),
            until = until.as_secs(),
            "xmem breakdown on (VICTORY_XMEM_BREAKDOWN): a breakdown every {} s until {} s into the world",
            every.as_secs(),
            until.as_secs()
        );
        loop {
            std::thread::sleep(every);
            let world = victory_gpu::world_seconds();
            let last = world.is_some_and(|s| s >= until.as_secs_f64())
                // Without a world after 30 minutes, the last too.
                || began.elapsed() > Duration::from_secs(1800);
            let when = match world {
                Some(s) => format!("at {:.0} s, {s:.0} s into the world", began.elapsed().as_secs_f64()),
                None => format!("at {:.0} s, before the world", began.elapsed().as_secs_f64()),
            };
            let p = process();
            // The walk outside our lock: the title's calls wait for nothing of it.
            let title: BTreeMap<usize, Region> = {
                let s = STATE.lock().unwrap_or_else(|e| e.into_inner());
                s.regions.iter().map(|(&at, r)| (at, Region { len: r.len, key: r.key, committed: r.committed })).collect()
            };
            let w = walk(&title);
            let text = {
                let mut s = STATE.lock().unwrap_or_else(|e| e.into_inner());
                s.host_committed();
                lines(&s, &when, p, Some(w))
            };
            for line in text {
                tracing::info!("{line}");
            }
            if last {
                tracing::info!("xmem breakdown: the last one");
                return;
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_follow_the_headers() {
        assert_eq!(bandwidth(0x283), "XMEM_GPU_OPTBW_REQ");
        assert_eq!(bandwidth(0x183), "XMEM_STD_BW_PREF");
        assert_eq!(bandwidth(0x23), "bandwidth unset");
        assert_eq!(flag_names(0x21), "XMEM_CPU|bandwidth unset|XMEM_MAPPABLE");
        assert_eq!(flag_names(0x7283), "XMEM_GRAPHICS|XMEM_GPU_OPTBW_REQ|XMEM_40BIT_ADDRESS");
        assert_eq!(protect_names(0x2404), "PAGE_READWRITE|PAGE_WRITECOMBINE|PAGE_GRAPHICS_READWRITE");
        assert_eq!(protect_names(0x22004), "PAGE_READWRITE|PAGE_GRAPHICS_READWRITE|PAGE_GRAPHICS_COHERENT");
        assert_eq!(Page::of(PAGES_64K | MEM_COMMIT).name(), "64K");
        assert_eq!(Page::of(PAGES_2M).name(), "2M");
        assert_eq!(Page::of(MEM_COMMIT).name(), "4K");
    }

    #[test]
    fn regions_count_commits_and_frees() {
        let mut s = State::default();
        // A reservation, committed in two parts, decommitted in part, released.
        s.virtual_alloc(0, 0x1_0000_0000, 8 * PAGE, 0x2000, 0x283, 0x2404);
        s.virtual_alloc(0x1_0000_0000, 0x1_0000_0000, 2 * PAGE, MEM_COMMIT, 0x283, 0x2404);
        s.virtual_alloc(0x1_0002_0000, 0x1_0002_0000, 2 * PAGE, MEM_COMMIT, 0x283, 0x2404);
        let key = Key { source: Source::Virtual, flags: 0x283, protect: 0x2404, page: Page::K4 };
        assert_eq!(s.tallies[&key], Tally { calls: 1, reserved: 8 * PAGE as u64, committed: 4 * PAGE as u64, peak: 4 * PAGE as u64 });
        s.virtual_free(0x1_0000_0000, PAGE, MEM_DECOMMIT);
        assert_eq!(s.tallies[&key].committed, 3 * PAGE as u64);
        // Splitting a placeholder frees nothing; memory we never saw is left alone.
        s.virtual_free(0x1_0000_0000, PAGE, MEM_RELEASE | 0x2);
        s.virtual_free(0x9_0000_0000, 0, MEM_RELEASE);
        assert_eq!(s.tallies[&key].reserved, 8 * PAGE as u64);
        s.virtual_free(0x1_0000_0000, 0, MEM_RELEASE);
        assert_eq!((s.tallies[&key].reserved, s.tallies[&key].committed, s.tallies[&key].peak), (0, 0, 4 * PAGE as u64));
        // Committed whole at once.
        s.virtual_alloc(0, 0x2_0000_0000, 4 * PAGE, MEM_COMMIT | 0x2000, 0x183, 0x22004);
        let lines = lines(&s, "now", Process::default(), None);
        assert!(lines[1].contains("XMEM_STD_BW_PREF 0 MB committed of 0 MB"), "{lines:?}");
        assert!(lines.iter().any(|l| l.contains("flags 0x183 (XMEM_GRAPHICS|XMEM_STD_BW_PREF) protect 0x22004")), "{lines:?}");
    }

    #[test]
    fn the_walk_tells_the_title_from_the_rest() {
        let mut title = BTreeMap::new();
        let key = Key { source: Source::Virtual, flags: 0x283, protect: 0x2404, page: Page::M2 };
        title.insert(0x1_0000_0000, Region { len: 0x1000_0000, key, committed: 0x1000_0000 });
        let mut w = Walk::default();
        add_run(&mut w, &title, 0x1_0800_0000, 0x10_0000, 0x1_0000_0000, 0x1000_0000, 0x2_0000, 4);
        add_run(&mut w, &title, 0x5_0000_0000, 0x8000_0000, 0x5_0000_0000, 0x8000_0000, 0x2_0000, 0x404);
        add_run(&mut w, &title, 0x6_0000_0000, 0x1000, 0x6_0000_0000, 0x2000, 0x2_0000, 4);
        add_run(&mut w, &title, 0x7_0000_0000, 0x1_0000, 0x7_0000_0000, 0x1_0000, 0x4_0000, 4);
        assert_eq!(w.title_private, 0x10_0000);
        assert_eq!(w.other_private, [(0x1000, 1), (0, 0), (0, 0), (0x8000_0000, 1)]);
        assert_eq!((w.mapped, w.image), (0x1_0000, 0));
        assert_eq!(w.other_by_protect[&0x404], (0x8000_0000, 1));
        assert_eq!(w.other_by_protect[&4], (0x1000, 1));
        // A walk of this test's own process ends and finds committed memory.
        let real = walk(&BTreeMap::new());
        assert!(real.other_private.iter().map(|o| o.0).sum::<u64>() > 0 && real.image > 0);
        assert!(!real.largest.is_empty() && real.largest.windows(2).all(|p| p[0].2 >= p[1].2));
    }

    #[test]
    fn physical_pages_and_the_heap() {
        let mut s = State::default();
        s.physical_alloc(0x23, 0x100, 4, None);
        s.physical_free(&[0x100, 0x100 + FRAMES]);
        let key = Key { source: Source::Physical, flags: 0x23, protect: 0, page: Page::K64 };
        assert_eq!((s.tallies[&key].calls, s.tallies[&key].reserved), (1, 2 * PAGE as u64));
        // Allocator 5, memory type 2.
        let attributes = 5 << 16 | 2 << 29;
        s.heap(1000, attributes, true);
        s.heap(400, attributes, true);
        s.heap(1000, attributes, false);
        let heap = Key { source: Source::Heap, flags: 5 << 8 | 2, protect: 0, page: Page::K4 };
        assert_eq!(s.tallies[&heap], Tally { calls: 2, reserved: 400, committed: 400, peak: 1400 });
    }
}
