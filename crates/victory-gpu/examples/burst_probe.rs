//! What the driver adds in write-combined memory when the layer makes its
//! world-load burst of host copies: S shared buffers (custom heap, write-back,
//! L0, unordered access, as `Host::shared_buffer`) of K KiB each, made not
//! resident and then made resident (as `crate::host::resident`), mapped and
//! written; then C card buffers of 1 MiB (default heap, as `Host::uav_buffer`);
//! then one list copying R ranges of 1 KiB from shared buffers into card ones.
//! After each step: private bytes and write-combined private memory.
//!
//!     cargo run --release -p victory-gpu --example burst_probe [S] [K] [C] [R] [resident 0/1]
use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::System::Threading::{CreateEventW, INFINITE, WaitForSingleObject};
use windows::core::Interface;

fn private_mb() -> f64 {
    use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut c: PROCESS_MEMORY_COUNTERS_EX = unsafe { std::mem::zeroed() };
    c.cb = size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
    // SAFETY: our own process, a counters structure of the size given.
    unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), (&raw mut c).cast(), c.cb) };
    c.PrivateUsage as f64 / (1 << 20) as f64
}

/// (write-combined committed MB, its allocations, read-write private committed MB)
fn memory() -> (f64, usize, f64) {
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_PRIVATE, MEMORY_BASIC_INFORMATION, PAGE_WRITECOMBINE, VirtualQuery};
    let (mut wc, mut rw) = (0u64, 0u64);
    let mut bases = std::collections::HashSet::new();
    let mut at = 0usize;
    loop {
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: a query of our own address space.
        if unsafe { VirtualQuery(at as *const _, &mut info, size_of::<MEMORY_BASIC_INFORMATION>()) } == 0 {
            break;
        }
        if info.State == MEM_COMMIT && info.Type == MEM_PRIVATE {
            if info.Protect & PAGE_WRITECOMBINE != 0 {
                wc += info.RegionSize as u64;
                bases.insert(info.AllocationBase as usize);
            } else {
                rw += info.RegionSize as u64;
            }
        }
        at = info.BaseAddress as usize + info.RegionSize;
    }
    let mb = |b: u64| b as f64 / (1 << 20) as f64;
    (mb(wc), bases.len(), mb(rw))
}

fn say(step: &str) {
    let (wc, n, rw) = memory();
    println!("{step:58} private {:8.0} MB; write-combined {wc:7.0} MB in {n:4} allocations; read-write {rw:7.0} MB", private_mb());
}

fn main() -> windows::core::Result<()> {
    let a: Vec<u64> = std::env::args().skip(1).filter_map(|a| a.parse().ok()).collect();
    let arg = |i: usize, d: u64| a.get(i).copied().unwrap_or(d);
    let (shared_n, shared_kb, card_n, ranges, not_resident) = (arg(0, 5000), arg(1, 512), arg(2, 1000), arg(3, 200_000), arg(4, 1) == 1);
    // SAFETY: plain D3D12 calls with valid out pointers; the list is waited for.
    unsafe {
        let mut device: Option<ID3D12Device> = None;
        D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device)?;
        let device = device.unwrap();
        let queue: ID3D12CommandQueue =
            device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() })?;
        let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?;
        let event = CreateEventW(None, false, false, None)?;
        say("device");
        let flags = if not_resident { D3D12_HEAP_FLAG_CREATE_NOT_RESIDENT } else { D3D12_HEAP_FLAG_NONE };
        let make = |props: D3D12_HEAP_PROPERTIES, size: u64| -> windows::core::Result<ID3D12Resource> {
            let mut r: Option<ID3D12Resource> = None;
            device.CreateCommittedResource(
                &props,
                flags,
                &D3D12_RESOURCE_DESC {
                    Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                    Width: size,
                    Height: 1,
                    DepthOrArraySize: 1,
                    MipLevels: 1,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                    Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                    ..Default::default()
                },
                D3D12_RESOURCE_STATE_COMMON,
                None,
                &mut r,
            )?;
            let r = r.unwrap();
            if not_resident {
                device.MakeResident(&[Some(r.cast::<ID3D12Pageable>()?)])?;
            }
            Ok(r)
        };
        let shared_props = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_CUSTOM,
            CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_WRITE_BACK,
            MemoryPoolPreference: D3D12_MEMORY_POOL_L0,
            ..Default::default()
        };
        let bytes = shared_kb << 10;
        let mut shared = Vec::with_capacity(shared_n as usize);
        for _ in 0..shared_n {
            let r = make(shared_props, bytes)?;
            let mut data = std::ptr::null_mut();
            r.Map(0, None, Some(&mut data))?;
            std::ptr::write_bytes(data.cast::<u8>(), 1, bytes as usize);
            shared.push(r);
        }
        say(&format!("{shared_n} shared buffers of {shared_kb} KiB, resident, written"));
        let card_props = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
        let mut card = Vec::with_capacity(card_n as usize);
        for _ in 0..card_n {
            card.push(make(card_props, 1 << 20)?);
        }
        say(&format!("{card_n} card buffers of 1 MiB"));
        let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)?;
        let list: ID3D12GraphicsCommandList = device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None)?;
        for i in 0..ranges {
            let s = &shared[(i % shared_n) as usize];
            let c = &card[(i % card_n.max(1)) as usize];
            let off = (i * 1024) % (bytes.min(1 << 20) - 1024);
            list.CopyBufferRegion(c, off, s, off, 1024);
        }
        list.Close()?;
        say(&format!("one list recorded {ranges} copies of 1 KiB over them"));
        queue.ExecuteCommandLists(&[Some(list.cast()?)]);
        queue.Signal(&fence, 1)?;
        fence.SetEventOnCompletion(1, event)?;
        WaitForSingleObject(event, INFINITE);
        say("  ... ran");
        drop(list);
        drop(allocator);
        drop(card);
        say("list and card buffers released");
        drop(shared);
        say("shared buffers released");
        // Texture blocks as `crate::pool` makes them: 64 MiB default heaps.
        let mut blocks = Vec::new();
        for _ in 0..16 {
            let mut heap: Option<ID3D12Heap> = None;
            device.CreateHeap(
                &D3D12_HEAP_DESC {
                    SizeInBytes: 64 << 20,
                    Properties: D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
                    Alignment: 0,
                    Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_NON_RT_DS_TEXTURES,
                },
                &mut heap,
            )?;
            blocks.push(heap.unwrap());
        }
        say("16 texture blocks of 64 MiB (default heaps)");
        drop(blocks);
        say("  ... released");
    }
    Ok(())
}
