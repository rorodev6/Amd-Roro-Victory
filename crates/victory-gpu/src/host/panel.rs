//! The run's numbers on the picture, in every build (`VICTORY_PANEL=1`; off
//! by default; F1 or the settings menu shows and hides it while our window
//! has the focus). F1 shows a metrics strip and frame time history, and F8
//! opens the command console. The pictures are cached between samples and
//! copied onto the swap chain's
//! buffer, behind the title's picture: saved frames and the frame recorder
//! see the title's own.

use std::sync::Arc;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, VK_DOWN, VK_END, VK_ESCAPE, VK_F1, VK_NEXT, VK_PRIOR, VK_UP,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};

use super::font::{colours, glyph};
use super::{Host, HostList, transition};

#[path = "panel_ui.rs"]
mod ui;

/// How often the numbers change.
const EVERY: Duration = Duration::from_millis(500);

/// A character's dots, and with the space beside and below it.
const GLYPH: (u32, u32) = (5, 7);
const CELL: (u32, u32) = (6, 9);
/// Characters in a line, lines, and the box's rim in dots.
const COLUMNS: u32 = 72;
const LINES: u32 = 3;
const CONSOLE_COLUMNS: u32 = 230;
const CONSOLE_LINES: u32 = 20;
const GRAPH: Shape = Shape {
    columns: 36,
    lines: 13,
};
const GRAPH_SAMPLES: usize = 60;
const COMMAND_MAX: usize = 96;
const RIM: u32 = 3;

/// The texts are put into one of these in turn: the card reads the others,
/// at most half a second old.
const UPLOADS: usize = 4;

fn asked() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_PANEL"))
}

/// Whether it is shown now.
pub(super) fn shown() -> &'static AtomicBool {
    static SHOWN: OnceLock<AtomicBool> = OnceLock::new();
    SHOWN.get_or_init(|| AtomicBool::new(asked()))
}

/// F1/F8 edges collected off the render thread so a short press is not lost
/// when the game presents slowly.
fn key_presses() -> &'static Arc<std::sync::Mutex<std::collections::VecDeque<u16>>> {
    static PRESSES: OnceLock<Arc<std::sync::Mutex<std::collections::VecDeque<u16>>>> =
        OnceLock::new();
    PRESSES.get_or_init(|| {
        let presses = Arc::new(std::sync::Mutex::new(std::collections::VecDeque::new()));
        let worker_presses = Arc::clone(&presses);
        let _ = std::thread::Builder::new()
            .name("panel hotkeys".into())
            .spawn(move || {
                const WATCHED: [u16; 1] = [VK_F1];
                let mut was_down = [false; WATCHED.len()];
                loop {
                    std::thread::sleep(Duration::from_millis(10));
                    let mut process = 0;
                    // SAFETY: plain queries; room for the answer.
                    unsafe { GetWindowThreadProcessId(GetForegroundWindow(), &mut process) };
                    let ours = process == std::process::id();
                    for (i, &key) in WATCHED.iter().enumerate() {
                        // SAFETY: a plain query.
                        let down = ours && unsafe { GetAsyncKeyState(i32::from(key)) } < 0;
                        if down && !was_down[i] {
                            let mut presses =
                                worker_presses.lock().unwrap_or_else(|e| e.into_inner());
                            if presses.len() < 8 {
                                presses.push_back(key);
                            }
                        }
                        was_down[i] = down;
                    }
                }
            });
        presses
    })
}

fn pressed(key: u16) -> bool {
    let mut presses = key_presses().lock().unwrap_or_else(|e| e.into_inner());
    let Some(index) = presses.iter().position(|&pressed| pressed == key) else {
        return false;
    };
    presses.remove(index);
    true
}

/// Whether the interactive developer console is shown (F8).
fn console_shown() -> &'static AtomicBool {
    &crate::DEV_CONSOLE_OPEN
}

struct ConsoleState {
    input: String,
    history: std::collections::VecDeque<String>,
    history_at: Option<usize>,
    output: std::collections::VecDeque<String>,
    status: Vec<String>,
    level: &'static str,
    filter: String,
    offset: usize,
}

impl Default for ConsoleState {
    fn default() -> Self {
        let mut output = std::collections::VecDeque::new();
        output.push_back("Type HELP for available diagnostic commands.".to_owned());
        Self {
            input: String::new(),
            history: std::collections::VecDeque::new(),
            history_at: None,
            output,
            status: Vec::new(),
            level: "ALL",
            filter: String::new(),
            offset: 0,
        }
    }
}

fn console_state() -> &'static std::sync::Mutex<ConsoleState> {
    static STATE: OnceLock<std::sync::Mutex<ConsoleState>> = OnceLock::new();
    STATE.get_or_init(|| std::sync::Mutex::new(ConsoleState::default()))
}

fn console_push(state: &mut ConsoleState, line: impl Into<String>) {
    if state.output.len() >= 64 {
        state.output.pop_front();
    }
    state.output.push_back(line.into());
}

fn run_console_command(state: &mut ConsoleState, command: &str) {
    let command = command.trim();
    if command.is_empty() {
        return;
    }
    if state
        .history
        .back()
        .is_none_or(|previous| previous != command)
    {
        if state.history.len() == 32 {
            state.history.pop_front();
        }
        state.history.push_back(command.to_owned());
    }
    state.history_at = None;
    console_push(state, format!("> {command}"));
    let (verb, argument) = command.split_once(' ').unwrap_or((command, ""));
    let argument = argument.trim();
    match verb.to_ascii_lowercase().as_str() {
        "help" | "?" => {
            console_push(state, "HELP  STATUS  FPS  MEMORY  WARNINGS  CLEAR");
            console_push(state, "FILTER <TEXT>  LEVEL ALL/WARN/ERROR");
            console_push(state, "PAGE UP/DOWN SCROLL THE LOG. END FOLLOWS LIVE.");
        }
        "filter" => {
            state.filter = argument.to_ascii_uppercase();
            state.offset = 0;
        }
        "level" => {
            match argument.to_ascii_uppercase().as_str() {
                "ALL" => state.level = "ALL",
                "WARN" => state.level = "WARN",
                "ERROR" => state.level = "ERROR",
                _ => {
                    console_push(state, "USE LEVEL ALL, LEVEL WARN OR LEVEL ERROR.");
                    return;
                }
            }
            state.offset = 0;
        }
        "status" => {
            for line in state.status.clone() {
                console_push(state, line);
            }
        }
        "fps" => console_push(
            state,
            state
                .status
                .first()
                .cloned()
                .unwrap_or_else(|| "FPS STATUS WARMING".to_owned()),
        ),
        "memory" => {
            for line in state.status.iter().skip(2).cloned().collect::<Vec<_>>() {
                console_push(state, line);
            }
        }
        "warnings" => {
            let events = victory_core::logging::recent_warnings(8);
            if events.is_empty() {
                console_push(state, "No warnings or errors recorded.");
            } else {
                for event in events {
                    console_push(state, event);
                }
            }
        }
        "clear" => {
            state.output.clear();
            console_push(state, "Console output cleared. Type HELP for commands.");
        }
        "version" => console_push(state, "VICTORY AMD RORO DEVELOPER CONSOLE"),
        other => console_push(state, format!("Unknown command: {other}. Type HELP.")),
    }
}

/// Receives translated characters from the game's window procedure while F8 is open.
pub(super) fn dev_console_char(character: char) {
    if !console_shown().load(Ordering::Relaxed) {
        return;
    }
    let mut state = console_state().lock().unwrap_or_else(|e| e.into_inner());
    match character {
        '\r' | '\n' => {
            let command = std::mem::take(&mut state.input);
            run_console_command(&mut state, &command);
        }
        '\u{8}' => {
            state.input.pop();
            state.history_at = None;
        }
        c if !c.is_control() && c.is_ascii() && state.input.len() < COMMAND_MAX => {
            state.input.push(c.to_ascii_uppercase());
            state.history_at = None;
        }
        _ => {}
    }
}

/// F8 remains the visibility toggle; Escape and the arrows manage the input line.
pub(super) fn dev_console_key(key: u16) {
    if !console_shown().load(Ordering::Relaxed) {
        return;
    }
    if key == VK_ESCAPE {
        console_shown().store(false, Ordering::Relaxed);
        return;
    }
    let mut state = console_state().lock().unwrap_or_else(|e| e.into_inner());
    match key {
        VK_UP if !state.history.is_empty() => {
            let at = state
                .history_at
                .unwrap_or(state.history.len())
                .saturating_sub(1);
            state.history_at = Some(at);
            state.input = state.history[at].clone();
        }
        VK_DOWN => {
            if let Some(at) = state.history_at {
                if at + 1 < state.history.len() {
                    state.history_at = Some(at + 1);
                    state.input = state.history[at + 1].clone();
                } else {
                    state.history_at = None;
                    state.input.clear();
                }
            }
        }
        VK_PRIOR => state.offset = (state.offset + 8).min(96),
        VK_NEXT => state.offset = state.offset.saturating_sub(8),
        VK_END => state.offset = 0,
        _ => {}
    }
}

/// Toggle F8 from the game's own window procedure so a slow or occluded
/// presenter cannot miss the key edge.
pub(super) fn dev_console_toggle() {
    let open = !console_shown().load(Ordering::Relaxed);
    console_shown().store(open, Ordering::Relaxed);
}

/// A box's characters in a line, and lines.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) struct Shape {
    columns: u32,
    lines: u32,
}

/// The numbers panel's box.
const PANEL: Shape = Shape {
    columns: COLUMNS,
    lines: LINES,
};

/// The box's size in pixels, a dot being `scale` of them each way.
const fn size(shape: Shape, scale: u32) -> (u32, u32) {
    (
        (shape.columns * CELL.0 + 2 * RIM) * scale,
        (shape.lines * CELL.1 + 2 * RIM) * scale,
    )
}

/// Pixels to a dot for a picture that high: a 720-line screenshot of it
/// shows one and a third.
fn scale(height: u32) -> u32 {
    (height.saturating_add(270) / 540).max(1)
}

/// Whether a dot of the picture of `lines` is white.
fn lit(lines: &[String], shape: Shape, x: u32, y: u32) -> bool {
    let (Some(x), Some(y)) = (x.checked_sub(RIM), y.checked_sub(RIM)) else {
        return false;
    };
    if x % CELL.0 >= GLYPH.0 || y % CELL.1 >= GLYPH.1 || x / CELL.0 >= shape.columns {
        return false;
    }
    let Some(&c) = lines
        .get((y / CELL.1) as usize)
        .and_then(|l| l.as_bytes().get((x / CELL.0) as usize))
    else {
        return false;
    };
    (glyph(c.to_ascii_uppercase())[(y % CELL.1) as usize] >> (GLYPH.0 - 1 - x % CELL.0)) & 1 != 0
}

/// The box as rows of `pitch` bytes.
fn painted(
    lines: &[String],
    shape: Shape,
    scale: u32,
    colours: [&[u8]; 2],
    pitch: usize,
) -> Vec<u8> {
    let (width, height) = size(shape, scale);
    let bytes = colours[0].len();
    let mut out = vec![0; pitch * height as usize];
    for y in 0..height / scale {
        let top = pitch * (y * scale) as usize;
        for x in 0..width / scale {
            let colour = colours[usize::from(lit(lines, shape, x, y))];
            for i in 0..scale {
                let at = top + (x * scale + i) as usize * bytes;
                out[at..at + bytes].copy_from_slice(colour);
            }
        }
        for i in 1..scale as usize {
            out.copy_within(top..top + pitch, top + i * pitch);
        }
    }
    out
}

fn overlay_format(format: DXGI_FORMAT) -> Option<ui::Format> {
    Some(match format {
        DXGI_FORMAT_R8G8B8A8_UNORM => ui::Format::Rgba,
        DXGI_FORMAT_B8G8R8A8_UNORM => ui::Format::Bgra,
        DXGI_FORMAT_R10G10B10A2_UNORM => ui::Format::Rgb10,
        DXGI_FORMAT_R16G16B16A16_FLOAT => ui::Format::ScRgb,
        _ => return None,
    })
}

/// The counters read for it. They grow, and go back to 0 with the frame-rate
/// line (right behind a look of ours).
#[derive(Clone, Copy, Default)]
struct Counters([u64; COUNTERS]);

const COUNTERS: usize = 11;

impl Counters {
    fn now() -> Counters {
        use super::{CARD_CLOCK_US, COPY_BACK, PREPARING};
        #[cfg(feature = "diagnostics")]
        let recording = crate::copystat::peek(crate::copystat::C::RecordNs);
        #[cfg(not(feature = "diagnostics"))]
        let recording = 0;
        let get = |a: &std::sync::atomic::AtomicU64| a.load(Ordering::Relaxed);
        Counters([
            super::worked(),
            get(&CARD_CLOCK_US[0]),
            get(&CARD_CLOCK_US[1]),
            get(&CARD_CLOCK_US[2]),
            get(&PREPARING[3]),
            get(&COPY_BACK[0]),
            get(&COPY_BACK[1]),
            get(&crate::shadow::CARD_STATS[0]),
            crate::draw::dropped_now(),
            recording,
            crate::draw::drawn(),
        ])
    }

    /// What came since `before`, per frame.
    fn since(self, before: Counters, frames: f64) -> [f64; COUNTERS] {
        let mut out = [0.0; COUNTERS];
        for (i, out) in out.iter_mut().enumerate() {
            let (was, is) = (before.0[i], self.0[i]);
            *out = if is >= was { is - was } else { is } as f64 / frames;
        }
        out
    }
}

/// The process's memory in bytes: in physical memory, and committed
/// (private bytes).
fn process_memory() -> (u64, u64) {
    use windows_sys::Win32::System::ProcessStatus::{
        K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut c = PROCESS_MEMORY_COUNTERS {
        cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        ..Default::default()
    };
    // SAFETY: our own process and a sized structure.
    unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.cb) };
    (c.WorkingSetSize as u64, c.PagefileUsage as u64)
}

/// The frame generation line: `per` frames shown for each one rendered.
fn generated(fps: f64, per: u32) -> String {
    match per {
        0 | 1 => "FRAME GEN OFF".to_owned(),
        per => format!("FRAME GEN {per}X  SHOWN {:.1} FPS", fps * f64::from(per)),
    }
}

fn strip_values(c: &[f64; COUNTERS], ms: f64, host: &Host) -> [(String, String); 5] {
    let gib = |bytes: u64| bytes as f64 / (1u64 << 30) as f64;
    let (_, private) = process_memory();
    let vram = host.video_memory().map_or_else(
        || "UNAVAILABLE".to_owned(),
        |[budget, used, _, _]| format!("{:.1}/{:.1} GB", gib(used), gib(budget)),
    );
    [
        (
            "RENDERED FPS".to_owned(),
            format!("{:.1}", 1e3 / ms.max(0.001)),
        ),
        ("AVG FRAME".to_owned(), format!("{ms:.1} MS")),
        (
            "GPU EST.".to_owned(),
            format!("{:.1} MS", (ms - c[1] / 1e3).max(0.0)),
        ),
        ("LOCAL VRAM".to_owned(), vram),
        ("COMMIT".to_owned(), format!("{:.1} GB", gib(private))),
    ]
}

#[derive(Clone, Copy)]
struct MemorySample {
    at: Instant,
    private: u64,
}

/// A small rolling sample. Growth is a signal to inspect, not proof of a leak.
fn private_growth() -> Option<(u64, i128)> {
    static SAMPLES: OnceLock<std::sync::Mutex<std::collections::VecDeque<MemorySample>>> =
        OnceLock::new();
    let now = Instant::now();
    let (_, private) = process_memory();
    let samples = SAMPLES.get_or_init(Default::default);
    let mut samples = samples.lock().unwrap_or_else(|e| e.into_inner());
    if samples
        .back()
        .is_none_or(|s| now.duration_since(s.at) >= Duration::from_secs(2))
    {
        samples.push_back(MemorySample { at: now, private });
    }
    while samples.len() > 1
        && now.duration_since(samples.front().expect("sample exists").at) > Duration::from_secs(60)
    {
        samples.pop_front();
    }
    let first = *samples.front()?;
    let age = now.duration_since(first.at).as_secs();
    (age >= 55).then_some((age, private as i128 - first.private as i128))
}

fn console_line(line: &str) -> String {
    line.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric()
                || matches!(
                    c,
                    ' ' | '.'
                        | ':'
                        | '/'
                        | '\\'
                        | '-'
                        | '_'
                        | '>'
                        | '?'
                        | '='
                        | '['
                        | ']'
                        | '+'
                        | '%'
                )
            {
                c.to_ascii_uppercase()
            } else {
                ' '
            }
        })
        .take(CONSOLE_COLUMNS as usize)
        .collect()
}

/// Runtime diagnostics, recent warnings, command output, and the editable F8 prompt.
fn console_text(c: &[f64; COUNTERS], ms: f64, host: &Host) -> Vec<String> {
    let gb = |bytes: u64| bytes as f64 / (1u64 << 30) as f64;
    let (working, private) = process_memory();
    let [budget, used, _, shared] = host.video_memory().unwrap_or_default();
    let fps = 1e3 / ms.max(0.001);
    let frame = format!(
        "FPS {fps:.1}   FRAME {ms:.1} MS   DRAWS {:.0}   DROPPED {:.0}",
        c[10], c[8]
    );
    let gpu = format!(
        "GPU {:.1} MS   COPY {:.1} MS   VRAM {:.1}/{:.1} GB   SHARED {:.1} GB",
        (ms - c[1] / 1e3).max(0.0),
        c[5] / 1e3,
        gb(used),
        gb(budget),
        gb(shared)
    );
    let commit = match private_growth() {
        Some((age, delta)) => format!(
            "COMMIT {:.1} GB  {:+.0} MB / {age} S   RESIDENT {:.1} GB",
            gb(private),
            delta as f64 / (1 << 20) as f64,
            gb(working)
        ),
        None => format!(
            "COMMIT {:.1} GB  TREND WARMING   RESIDENT {:.1} GB",
            gb(private),
            gb(working)
        ),
    };
    let status = vec![
        console_line(&frame),
        console_line(&gpu),
        console_line(&commit),
    ];
    let events = victory_core::logging::recent_warnings(96);
    let mut state = console_state().lock().unwrap_or_else(|e| e.into_inner());
    state.status.clone_from(&status);
    let filtered: Vec<_> = events
        .iter()
        .filter(|event| state.level == "ALL" || event.starts_with(state.level))
        .filter(|event| {
            state.filter.is_empty() || event.to_ascii_uppercase().contains(&state.filter)
        })
        .collect();
    state.offset = state.offset.min(filtered.len().saturating_sub(10));
    let end = filtered.len() - state.offset;
    let visible = &filtered[end.saturating_sub(10)..end];
    let mut lines = vec![
        "YET ANOTHER VI   /   RUNTIME CONSOLE".to_owned(),
        format!(
            "LEVEL {}   FILTER {}   {}",
            state.level,
            if state.filter.is_empty() {
                "NONE"
            } else {
                &state.filter
            },
            if state.offset == 0 { "LIVE" } else { "HISTORY" }
        ),
        format!(
            "{frame}   /   {}",
            generated(fps, crate::streamline::shown_per_frame())
        ),
        "EVENT LOG   /   WARNINGS AND ERRORS".to_owned(),
    ];
    if visible.is_empty() {
        lines.push("INFO | NO EVENTS MATCH".to_owned());
    } else {
        lines.extend(visible.iter().filter_map(|event| {
            let (level, message) = event.split_once(' ')?;
            Some(format!("{level} | {}", console_line(message)))
        }));
    }
    lines.resize(14, String::new());
    lines.push("COMMAND OUTPUT".to_owned());
    let tail = state.output.len().saturating_sub(3);
    lines.extend(
        state
            .output
            .iter()
            .skip(tail)
            .map(|line| console_line(line)),
    );
    lines.resize(18, String::new());
    lines.push(format!("> {}_", console_line(&state.input)));
    lines.push(
        "ENTER RUN   UP/DOWN COMMAND HISTORY   PGUP/PGDN LOG   END LIVE   ESC CLOSE".to_owned(),
    );
    lines
}

/// The buffers of a box that size and format.
struct Buffers {
    shape: Shape,
    format: DXGI_FORMAT,
    scale: u32,
    pitch: u32,
    uploads: Vec<(ID3D12Resource, *mut u8)>,
    card: ID3D12Resource,
    /// The upload written last.
    turn: usize,
    /// It is not in the card's buffer yet.
    fresh: bool,
}

// SAFETY: free-threaded resources, and memory only written under the presenter's lock.
unsafe impl Send for Buffers {}

impl Buffers {
    fn new(host: &Host, shape: Shape, format: DXGI_FORMAT, scale: u32) -> Option<Buffers> {
        let (width, height) = size(shape, scale);
        let pitch = (width * colours(format)?[0].len() as u32).next_multiple_of(256);
        let bytes = u64::from(pitch) * u64::from(height);
        let uploads = (0..UPLOADS)
            .map(|_| host.upload_buffer(bytes))
            .collect::<Option<Vec<_>>>()?;
        let heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_DEFAULT,
            ..Default::default()
        };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: bytes,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        let mut card: Option<ID3D12Resource> = None;
        // SAFETY: plain creation of a buffer.
        unsafe {
            host.device
                .CreateCommittedResource(
                    &heap,
                    D3D12_HEAP_FLAG_NONE,
                    &desc,
                    D3D12_RESOURCE_STATE_COMMON,
                    None,
                    &mut card,
                )
                .ok()?;
        }
        Some(Buffers {
            shape,
            format,
            scale,
            pitch,
            uploads,
            card: card?,
            turn: 0,
            fresh: false,
        })
    }

    fn write(&mut self, lines: &[String]) {
        if let Some(colours) = colours(self.format) {
            let picture = painted(lines, self.shape, self.scale, colours, self.pitch as usize);
            self.write_picture(&picture);
        }
    }

    fn write_picture(&mut self, picture: &[u8]) {
        self.turn = (self.turn + 1) % UPLOADS;
        // SAFETY: a mapped upload buffer of the picture's size, which the card read a second or more ago.
        unsafe {
            std::ptr::copy_nonoverlapping(
                picture.as_ptr(),
                self.uploads[self.turn].1,
                picture.len(),
            )
        };
        self.fresh = true;
    }

    /// Records the copy of the box onto `back` (of `width` x `height`, in the
    /// state to be copied into), its upper left corner at `at`.
    fn copy(
        &mut self,
        host_list: &HostList,
        back: &ID3D12Resource,
        at: (u32, u32),
        (width, height): (u32, u32),
    ) {
        let (w, h) = size(self.shape, self.scale);
        if at.0 >= width || at.1 >= height {
            return;
        }
        host_list.keep(&self.card);
        let list = &host_list.list;
        // SAFETY: an open list and live resources; the box lies within both.
        unsafe {
            if std::mem::take(&mut self.fresh) {
                host_list.keep(&self.uploads[self.turn].0);
                list.CopyResource(&self.card, &self.uploads[self.turn].0);
                list.ResourceBarrier(&[transition(
                    &self.card,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                )]);
            }
            let from = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(&self.card),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                        Offset: 0,
                        Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                            Format: self.format,
                            Width: w,
                            Height: h,
                            Depth: 1,
                            RowPitch: self.pitch,
                        },
                    },
                },
            };
            let to = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(back),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    SubresourceIndex: 0,
                },
            };
            let part = D3D12_BOX {
                left: 0,
                top: 0,
                front: 0,
                right: w.min(width - at.0),
                bottom: h.min(height - at.1),
                back: 1,
            };
            list.CopyTextureRegion(&to, at.0, at.1, 0, &from, Some(&part));
        }
    }
}

#[derive(Default)]
struct Surface {
    buffers: Option<Buffers>,
    dirty: bool,
    failed_at: Option<(Shape, DXGI_FORMAT, u32)>,
}

impl Surface {
    fn draw(
        &mut self,
        host: &Host,
        list: &HostList,
        back: &ID3D12Resource,
        frame: (u32, u32),
        format: DXGI_FORMAT,
        shape: Shape,
        at: (u32, u32),
        paint: impl FnOnce(ui::Canvas) -> Vec<u8>,
    ) {
        let scale = scale(frame.1);
        if self.failed_at == Some((shape, format, scale)) {
            return;
        }
        if self
            .buffers
            .as_ref()
            .is_none_or(|b| (b.shape, b.format, b.scale) != (shape, format, scale))
        {
            self.buffers = Buffers::new(host, shape, format, scale);
            self.failed_at = self.buffers.is_none().then_some((shape, format, scale));
            self.dirty = true;
        }
        let Some(buffers) = &mut self.buffers else {
            return;
        };
        if std::mem::take(&mut self.dirty) {
            let Some(pixel_format) = overlay_format(format) else {
                return;
            };
            let (w, h) = size(shape, 1);
            let picture = paint(ui::Canvas::new(
                w,
                h,
                scale,
                buffers.pitch as usize,
                pixel_format,
            ));
            buffers.write_picture(&picture);
        }
        buffers.copy(list, back, at, frame);
    }
}

/// The panel of a presenter.
pub(super) struct Panel {
    since: Instant,
    frames: u32,
    last: Instant,
    before: Counters,
    values: Vec<(String, String)>,
    samples: std::collections::VecDeque<f64>,
    console_lines: Vec<String>,
    strip: Surface,
    graph: Surface,
    console: Surface,
}

impl Panel {
    pub(super) fn new() -> Panel {
        let now = Instant::now();
        Panel {
            since: now,
            frames: 0,
            last: now,
            before: Counters::default(),
            values: Vec::new(),
            samples: std::collections::VecDeque::with_capacity(GRAPH_SAMPLES),
            console_lines: Vec::new(),
            strip: Surface::default(),
            graph: Surface::default(),
            console: Surface::default(),
        }
    }

    /// A frame was presented; the frame-rate line can reset the counters after this call.
    pub(super) fn frame(&mut self, line: bool) {
        if pressed(VK_F1) {
            if console_shown().swap(false, Ordering::Relaxed) {
                shown().store(true, Ordering::Relaxed);
            } else {
                shown().fetch_xor(true, Ordering::Relaxed);
            }
        }
        let console = console_shown().load(Ordering::Relaxed);
        if !shown().load(Ordering::Relaxed) && !console {
            self.frames = 0;
            return;
        }
        let now = Instant::now();
        if self.frames == 0 && now - self.last > 2 * EVERY {
            (self.since, self.before) = (now, Counters::now());
            self.samples.clear();
        }
        self.last = now;
        self.frames += 1;
        let elapsed = now - self.since;
        if elapsed < EVERY && !(line && elapsed * 2 >= EVERY) {
            return;
        }
        let Some(host) = super::host() else { return };
        let frames = f64::from(self.frames);
        let counters = Counters::now();
        let c = counters.since(self.before, frames);
        self.before = counters;
        let frame_ms = elapsed.as_secs_f64() * 1e3 / frames;
        if self.samples.len() == GRAPH_SAMPLES {
            self.samples.pop_front();
        }
        self.samples.push_back(frame_ms);
        if console {
            self.console_lines = console_text(&c, frame_ms, host);
            self.console.dirty = true;
        } else {
            self.values = strip_values(&c, frame_ms, host).into();
            self.strip.dirty = true;
            self.graph.dirty = true;
        }
        (self.since, self.frames) = (now, 0);
    }

    pub(super) fn draw(
        &mut self,
        host: &Host,
        list: &HostList,
        back: &ID3D12Resource,
        (width, height): (u32, u32),
        format: DXGI_FORMAT,
    ) {
        let overlay_open = console_shown().load(Ordering::Relaxed);
        if (!shown().load(Ordering::Relaxed) && !overlay_open) || overlay_format(format).is_none() {
            return;
        }
        #[cfg(feature = "diagnostics")]
        let _ours = crate::replay::record::unrecorded();
        let dot = scale(height);
        let margin = dot * 8;
        let fitted_columns = (width / dot).saturating_sub(2 * (8 + RIM)) / CELL.0;
        let frame = (width, height);
        if overlay_open {
            if !self.console_lines.is_empty() && fitted_columns >= 24 {
                let shape = Shape {
                    columns: fitted_columns.min(CONSOLE_COLUMNS),
                    lines: CONSOLE_LINES,
                };
                self.console.draw(
                    host,
                    list,
                    back,
                    frame,
                    format,
                    shape,
                    (margin, margin),
                    |canvas| canvas.console(&self.console_lines),
                );
            }
            return;
        }
        if self.values.is_empty() || fitted_columns < 40 {
            return;
        }
        let shape = Shape {
            columns: PANEL.columns.min(fitted_columns),
            ..PANEL
        };
        self.strip.draw(
            host,
            list,
            back,
            frame,
            format,
            shape,
            (margin, margin),
            |canvas| canvas.strip(&self.values),
        );
        let (w, h) = size(GRAPH, dot);
        if w + 2 * margin <= width && h + 2 * margin <= height {
            let at = (width - w - margin, height - h - margin);
            self.graph
                .draw(host, list, back, frame, format, GRAPH, at, |canvas| {
                    canvas.graph(&self.samples)
                });
        }
    }
}

/// How long the start's notice stays.
const NOTICE_FOR: Duration = Duration::from_secs(30);
/// The longest notice line, in characters.
const NOTICE_COLUMNS: u32 = 52;

/// What this card does for frame generation, said at the top of the picture
/// for the first [`NOTICE_FOR`] of a run (`crate::streamline::notice`); in
/// every build, nothing without a notice.
pub(super) struct Notice {
    lines: Vec<String>,
    shape: Shape,
    since: Option<Instant>,
    buffers: Option<Buffers>,
    written: bool,
    done: bool,
}

impl Notice {
    pub(super) fn new() -> Notice {
        // The first start of a new victory.exe says first that it restarts by itself (menu.rs).
        let warmup = super::menu::warmup_seconds()
            .map(super::menu::warmup_notice)
            .unwrap_or_default();
        let lines: Vec<String> = warmup
            .into_iter()
            .chain(crate::streamline::notice())
            .map(|l| l.to_ascii_uppercase())
            .collect();
        let columns = lines
            .iter()
            .map(|l| l.len() as u32)
            .max()
            .unwrap_or(0)
            .min(NOTICE_COLUMNS);
        let shape = Shape {
            columns,
            lines: lines.len() as u32,
        };
        Notice {
            done: lines.is_empty(),
            lines,
            shape,
            since: None,
            buffers: None,
            written: false,
        }
    }

    /// Records the copy of the notice onto `back` (as [`Panel::draw`]), at
    /// the top in the middle, while it is due.
    pub(super) fn draw(
        &mut self,
        host: &Host,
        list: &HostList,
        back: &ID3D12Resource,
        (width, height): (u32, u32),
        format: DXGI_FORMAT,
    ) {
        if self.done {
            return;
        }
        let since = *self.since.get_or_insert_with(Instant::now);
        if since.elapsed() > NOTICE_FOR {
            self.buffers = None;
            self.done = true;
            return;
        }
        #[cfg(feature = "diagnostics")]
        let _ours = crate::replay::record::unrecorded();
        let scale = scale(height);
        if self
            .buffers
            .as_ref()
            .is_none_or(|b| (b.format, b.scale) != (format, scale))
        {
            self.buffers = Buffers::new(host, self.shape, format, scale);
            self.written = false;
            if self.buffers.is_none() {
                self.done = true;
                return;
            }
        }
        let Some(buffers) = &mut self.buffers else {
            return;
        };
        if !std::mem::replace(&mut self.written, true) {
            buffers.write(&self.lines);
        }
        let (w, _) = size(self.shape, scale);
        let at = (width.saturating_sub(w) / 2, 24 * scale);
        buffers.copy(list, back, at, (width, height));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every character the lines use has its own picture, and no two look
    /// alike.
    #[test]
    fn characters_differ() {
        let used: Vec<u8> = (b'0'..=b'9').chain(b'A'..=b'Z').chain(*b"./- ").collect();
        for (i, a) in used.iter().enumerate() {
            assert_ne!(glyph(*a), glyph(b'#'), "{} has a picture", *a as char);
            assert!(glyph(*a).iter().all(|row| row >> GLYPH.0 == 0));
            for b in &used[i + 1..] {
                assert_ne!(glyph(*a), glyph(*b), "{} {}", *a as char, *b as char);
            }
        }
    }

    /// The frame generation line fits the box and says what is shown.
    #[test]
    fn generated_frames_are_told() {
        assert_eq!(generated(27.5, 1), "FRAME GEN OFF");
        assert_eq!(generated(27.5, 6), "FRAME GEN 6X  SHOWN 165.0 FPS");
        assert!(generated(999.9, 6).len() <= COLUMNS as usize);
    }

    #[test]
    fn developer_console_lines_fit_the_overlay_font() {
        let line = console_line("WARN target: pipeline refused — device lost");
        assert!(line.len() <= COLUMNS as usize);
        assert!(line.is_ascii());
        assert!(!line.contains('—'));
    }

    #[test]
    fn a_box_is_painted() {
        let lines = vec!["I".to_owned(), " i".to_owned()];
        for scale in [1, 2, 4] {
            let (width, height) = size(PANEL, scale);
            let pitch = (width * 4).next_multiple_of(256) as usize;
            let colours = colours(DXGI_FORMAT_R10G10B10A2_UNORM).unwrap();
            let picture = painted(&lines, PANEL, scale, colours, pitch);
            assert_eq!(picture.len(), pitch * height as usize);
            let at = |x: u32, y: u32| &picture[y as usize * pitch + x as usize * 4..][..4];
            // The rim is black, the first letter's top row lit in its middle.
            assert_eq!(at(0, 0), colours[0]);
            assert_eq!(at((RIM + 2) * scale, RIM * scale), colours[1]);
            assert_eq!(
                at((RIM + 2) * scale + scale - 1, RIM * scale + scale - 1),
                colours[1]
            );
            assert_eq!(at(RIM * scale, RIM * scale), colours[0]);
            // Small letters are shown as capitals, a line and a cell on.
            assert_eq!(
                at((RIM + CELL.0 + 2) * scale, (RIM + CELL.1) * scale),
                colours[1]
            );
            // Nothing past a line's end.
            assert_eq!(
                at((RIM + CELL.0 * 2 + 2) * scale, (RIM + CELL.1) * scale),
                colours[0]
            );
        }
    }

    #[test]
    fn counters_that_went_back_to_nothing_count_from_there() {
        let (mut a, mut b) = (Counters::default(), Counters::default());
        (a.0[0], b.0[0]) = (10, 30);
        (a.0[1], b.0[1]) = (50, 20);
        let c = b.since(a, 10.0);
        assert_eq!((c[0], c[1]), (2.0, 2.0));
    }
}
