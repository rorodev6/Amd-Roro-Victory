//! Which of the process's private memory is the CPU mappings of our own
//! buffers (diagnostics).
//!
//! The memory map line (`crate::copystat`) groups private allocations by
//! size and protection, and 2026-11-28's 70 % save showed 11.3 GB of them
//! write-combined (99 of 64 MB, 126 of 32 MB) and 10.9 GB read-write over
//! 1 MB, while the buffers this crate counts alive came to a fraction of
//! that. Here every buffer of ours that is mapped is noted with its mapping
//! and kind when it is made, and forgotten when the last reference to it
//! goes (an object of ours in its private data), so that the walk can say
//! of each allocation how much of it our live buffers lie in, and the rest
//! is the driver's (its command memory, and what it keeps of buffers gone).

use std::collections::BTreeMap;
use std::ffi::c_void;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering};

use windows::Win32::Graphics::Direct3D12::ID3D12Resource;
use windows::core::{GUID, HRESULT, IUnknown, Interface};

/// What a mapped buffer of ours is, by the helper that made it.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub(crate) enum Kind {
    /// `Host::upload_buffer`: staging, list scratch, texture staging blocks.
    Upload,
    /// `Host::shared_buffer`: host copies of title memory (write-back).
    Shared,
    /// `Host::mapped_card_buffer`: the card's memory through the BAR.
    CardMapped,
}

pub(crate) const KINDS: [Kind; 3] = [Kind::Upload, Kind::Shared, Kind::CardMapped];

/// Live mappings: start address to (bytes, kind).
static LIVE: Mutex<BTreeMap<usize, (u64, Kind)>> = Mutex::new(BTreeMap::new());

#[repr(C)]
struct Forget {
    methods: &'static [*const (); 3],
    references: AtomicU32,
    at: usize,
}

struct Methods([*const (); 3]);
// SAFETY: function addresses only.
unsafe impl Sync for Methods {}

static FORGET: Methods = Methods([query as *const (), add_ref as *const (), release as *const ()]);

unsafe extern "system" fn query(this: *mut c_void, iid: *const GUID, out: *mut *mut c_void) -> HRESULT {
    // SAFETY: COM's arguments.
    unsafe {
        if out.is_null() {
            return HRESULT(0x8000_4003_u32 as i32);
        }
        if iid.as_ref().is_some_and(|iid| *iid == IUnknown::IID) {
            add_ref(this);
            *out = this;
            return HRESULT(0);
        }
        *out = std::ptr::null_mut();
    }
    HRESULT(0x8000_4002_u32 as i32)
}

unsafe extern "system" fn add_ref(this: *mut c_void) -> u32 {
    // SAFETY: one of ours, alive while a reference to it is.
    unsafe { (*this.cast::<Forget>()).references.fetch_add(1, Ordering::Relaxed) + 1 }
}

unsafe extern "system" fn release(this: *mut c_void) -> u32 {
    // SAFETY: as above; the last reference frees the box it was made as.
    unsafe {
        let left = (*this.cast::<Forget>()).references.fetch_sub(1, Ordering::AcqRel) - 1;
        if left == 0 {
            let gone = Box::from_raw(this.cast::<Forget>());
            LIVE.lock().unwrap_or_else(|e| e.into_inner()).remove(&gone.at);
        }
        left
    }
}

/// `buffer`, mapped at `data` with `bytes`, is of `kind`: noted until it goes.
pub(crate) fn noted(buffer: &ID3D12Resource, data: *mut c_void, bytes: u64, kind: Kind) {
    const KEY: GUID = GUID::from_u128(0x2b1f3c4d_7e8a_4f60_9b2c_5d3e1a7c9f41);
    let at = data as usize;
    if at == 0 {
        return;
    }
    LIVE.lock().unwrap_or_else(|e| e.into_inner()).insert(at, (bytes, kind));
    let made = Box::into_raw(Box::new(Forget { methods: &FORGET.0, references: AtomicU32::new(1), at }));
    // SAFETY: a COM object of ours with one reference, which this takes and
    // drops at the end; the buffer takes its own.
    unsafe {
        let object = IUnknown::from_raw(made.cast());
        if buffer.SetPrivateDataInterface(&KEY, &object).is_err() {
            LIVE.lock().unwrap_or_else(|e| e.into_inner()).remove(&at);
        }
    }
}

/// Of `[start, start + len)`: the bytes our live mappings of each kind
/// ([`KINDS`]' order) begin in, and their count.
pub(crate) fn within(live: &BTreeMap<usize, (u64, Kind)>, start: usize, len: usize) -> [(u64, u64); 3] {
    let mut out = [(0u64, 0u64); 3];
    for (_, &(bytes, kind)) in live.range(start..start.saturating_add(len)) {
        let i = KINDS.iter().position(|&k| k == kind).unwrap_or(0);
        out[i].0 += bytes;
        out[i].1 += 1;
    }
    out
}

/// A copy of the live mappings, for a walk.
pub(crate) fn snapshot() -> BTreeMap<usize, (u64, Kind)> {
    LIVE.lock().unwrap_or_else(|e| e.into_inner()).clone()
}
