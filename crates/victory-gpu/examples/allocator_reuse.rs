//! Whether the driver gives back or reuses the write-combined memory of
//! command allocators: N allocators each record C small copies, all go, then N
//! new ones record the same; then one allocator records a big list and is reset
//! to record a small one, and finally the allocator alone is renewed. After each
//! step: private bytes and write-combined private memory (committed, in memory).
//!
//!     cargo run --release -p victory-gpu --example allocator_reuse [N] [C]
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

/// Write-combined private memory: committed MB, MB in memory, regions.
fn write_combined() -> (f64, f64, usize) {
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_PRIVATE, MEMORY_BASIC_INFORMATION, PAGE_WRITECOMBINE, VirtualQuery};
    use windows_sys::Win32::System::ProcessStatus::K32QueryWorkingSetEx;
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let (mut committed, mut present, mut regions) = (0u64, 0u64, 0usize);
    let mut at = 0usize;
    loop {
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: a query of our own address space.
        if unsafe { VirtualQuery(at as *const _, &mut info, size_of::<MEMORY_BASIC_INFORMATION>()) } == 0 {
            break;
        }
        if info.State == MEM_COMMIT && info.Type == MEM_PRIVATE && info.Protect & PAGE_WRITECOMBINE != 0 {
            committed += info.RegionSize as u64;
            regions += 1;
            let base = info.BaseAddress as usize;
            let mut asked: Vec<[usize; 2]> = (0..info.RegionSize).step_by(1 << 12).map(|o| [base + o, 0]).collect();
            // SAFETY: entries of two words, as the call fills them.
            if unsafe { K32QueryWorkingSetEx(GetCurrentProcess(), asked.as_mut_ptr().cast(), (asked.len() * 16) as u32) } != 0 {
                present += asked.iter().filter(|a| a[1] & 1 != 0).count() as u64 * (1 << 12);
            }
        }
        at = info.BaseAddress as usize + info.RegionSize;
    }
    let mb = |b: u64| b as f64 / (1 << 20) as f64;
    (mb(committed), mb(present), regions)
}

fn say(step: &str) {
    let (wc, wc_in, regions) = write_combined();
    println!("{step:60} private {:8.0} MB; write-combined {wc:7.0} MB committed ({wc_in:6.0} MB in memory, {regions} regions)", private_mb());
}

struct Rig {
    device: ID3D12Device,
    queue: ID3D12CommandQueue,
    fence: ID3D12Fence,
    event: windows::Win32::Foundation::HANDLE,
    value: u64,
    a: ID3D12Resource,
    b: ID3D12Resource,
}

impl Rig {
    unsafe fn record(&mut self, allocator: &ID3D12CommandAllocator, list: &ID3D12GraphicsCommandList, copies: usize) -> windows::core::Result<()> {
        unsafe {
            allocator.Reset()?;
            list.Reset(allocator, None)?;
            for i in 0..copies as u64 {
                list.CopyBufferRegion(&self.b, (i * 4) % (1 << 20), &self.a, (i * 16) % (1 << 20), 4);
            }
            list.Close()?;
            self.queue.ExecuteCommandLists(&[Some(list.cast()?)]);
            self.value += 1;
            self.queue.Signal(&self.fence, self.value)?;
            self.fence.SetEventOnCompletion(self.value, self.event)?;
            WaitForSingleObject(self.event, INFINITE);
        }
        Ok(())
    }

    unsafe fn lists(&mut self, n: usize, copies: usize) -> windows::core::Result<Vec<(ID3D12CommandAllocator, ID3D12GraphicsCommandList)>> {
        let mut lists = Vec::with_capacity(n);
        for _ in 0..n {
            // SAFETY: plain creation.
            let allocator: ID3D12CommandAllocator = unsafe { self.device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)? };
            let list: ID3D12GraphicsCommandList = unsafe { self.device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None)? };
            unsafe { list.Close()? };
            lists.push((allocator, list));
        }
        for (allocator, list) in &lists {
            // SAFETY: each list is waited for.
            unsafe { self.record(allocator, list, copies)? };
        }
        Ok(lists)
    }
}

fn main() -> windows::core::Result<()> {
    let args: Vec<usize> = std::env::args().skip(1).filter_map(|a| a.parse().ok()).collect();
    let (n, copies) = (args.first().copied().unwrap_or(500), args.get(1).copied().unwrap_or(20_000));
    // SAFETY: plain D3D12 calls with valid out pointers; every list is waited for.
    unsafe {
        let mut device: Option<ID3D12Device> = None;
        D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device)?;
        let device = device.unwrap();
        let queue: ID3D12CommandQueue =
            device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() })?;
        let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?;
        let event = CreateEventW(None, false, false, None)?;
        let buffer = |size: u64| -> windows::core::Result<ID3D12Resource> {
            let mut r: Option<ID3D12Resource> = None;
            device.CreateCommittedResource(
                &D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
                D3D12_HEAP_FLAG_NONE,
                &D3D12_RESOURCE_DESC {
                    Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                    Width: size,
                    Height: 1,
                    DepthOrArraySize: 1,
                    MipLevels: 1,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                    ..Default::default()
                },
                D3D12_RESOURCE_STATE_COMMON,
                None,
                &mut r,
            )?;
            Ok(r.unwrap())
        };
        let (a, b) = (buffer(1 << 20)?, buffer(1 << 20)?);
        let mut rig = Rig { device: device.clone(), queue, fence, event, value: 0, a, b };
        say("device and two buffers");
        let first = rig.lists(n, copies)?;
        say(&format!("1. {n} lists, each recorded {copies} copies"));
        drop(first);
        say("2. all released");
        let second = rig.lists(n, copies)?;
        say(&format!("3. {n} new lists, each recorded {copies} copies"));
        // Reset each to a tiny recording: kept (as a pooled list is)?
        for (allocator, list) in &second {
            rig.record(allocator, list, 10)?;
        }
        say("4. each reset and recorded 10 copies");
        // Renew each allocator (VICTORY_ALLOCATOR_TRIM's swap) and record 10.
        let mut renewed = Vec::with_capacity(n);
        for (old, list) in second {
            drop(old);
            let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)?;
            rig.record(&allocator, &list, 10)?;
            renewed.push((allocator, list));
        }
        say("5. each allocator renewed, recorded 10 copies");
        drop(renewed);
        say("6. all released");
        // Twice as many lists as before, as many copies: does it grow past step 3?
        let third = rig.lists(2 * n, copies)?;
        say(&format!("7. {} new lists, each recorded {copies} copies", 2 * n));
        drop(third);
        say("8. all released");
        // Few lists, each very big.
        let fourth = rig.lists(n / 10, copies * 10)?;
        say(&format!("9. {} new lists, each recorded {} copies", n / 10, copies * 10));
        drop(fourth);
        say("10. all released");
        // Upload buffers of the layer's sizes made, written and released twice:
        // given back, kept, or kept and reused?
        let upload = |size: u64| -> windows::core::Result<ID3D12Resource> {
            let mut r: Option<ID3D12Resource> = None;
            device.CreateCommittedResource(
                &D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_UPLOAD, ..Default::default() },
                D3D12_HEAP_FLAG_NONE,
                &D3D12_RESOURCE_DESC {
                    Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                    Width: size,
                    Height: 1,
                    DepthOrArraySize: 1,
                    MipLevels: 1,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                    ..Default::default()
                },
                D3D12_RESOURCE_STATE_GENERIC_READ,
                None,
                &mut r,
            )?;
            Ok(r.unwrap())
        };
        for (count, size) in [(40usize, 64u64 << 20), (40, 32 << 20), (200, 4 << 20), (2000, 256 << 10)] {
            for round in 0..2 {
                let mut alive = Vec::with_capacity(count);
                for _ in 0..count {
                    let r = upload(size)?;
                    let mut data = std::ptr::null_mut();
                    r.Map(0, None, Some(&mut data))?;
                    std::ptr::write_bytes(data.cast::<u8>(), 1, size as usize);
                    alive.push(r);
                }
                say(&format!("upload: {count} of {} KB alive, written (round {round})", size >> 10));
                drop(alive);
                say("  ... released");
            }
        }
    }
    Ok(())
}
