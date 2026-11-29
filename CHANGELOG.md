# Changelog: victory-stas

Build `stas`: the `daily-driver-lowmem` branch on top of `daily-driver`.
`victory.exe` is built from the same commit as this source tree.
Build command: `cargo build --locked --profile fast -p victory --features mimalloc`.

## Added since the first `victory-stas` bundle

- **`VICTORY_WORKING_SET_MB=<n>`** (from SmokinDoinksInAmish's `working_set.rs`). An opt-in hard
  ceiling on the game's working set, set before the game starts; n is in MB, at least 1024. Past
  it, Windows trims the game's own pages instead of the rest of the PC's. **It's off by default
  and not in `--low-memory`.** For 16 GB PCs use about 4,500 MB; on 32 GB, leave it off. It's
  for getting through a world load on 16 GB, not for speed; there it ran at 0.7–1.5 s per frame
  on an RTX 3050 laptop.
- **SHA-256 of `victory.exe`** printed before each start by `Play-LowMemory.cmd` and
  `play-foxhound.ps1`. The script also writes it into its log.
- **New colours for the F1 panel and the F3 menu:** a deep violet box with warm white text, the
  palette of Belo's HUD as SmokinDoinksInAmish carries it. Only the colours changed; the layout and
  the drawing code are as before.
- **Interrupted before a full comparison:** `VICTORY_DSTORAGE_IO=direct`, and `VICTORY_WINDOW_KB=64`
  with `VICTORY_WINDOWS_BAR_MB=3072`, both on top of `--low-memory`. One pass of each finished
  before the batch was stopped, which isn't enough to compare. Both switches were already in the
  tree and stay off by default.

## Added

- **`--low-memory` preset.** Start it with `victory play --low-memory`, `Play-LowMemory.cmd` or
  `scripts\play-foxhound.ps1 -LowMemory`. It is `--memory-stack` plus a VRAM budget scaled to the
  PC's RAM (`VICTORY_VRAM_BUDGET_RAM_PERCENT=30`). The budget never goes under 6,400 MiB, so 16 GB
  PCs stay clear of the ~4.8 GB cap where fps fell to ~13. The F3 menu and `--set` still override
  it, and restarts keep it.
- **`VICTORY_VRAM_BUDGET_RAM_PERCENT=<10-100>`.** Caps the VRAM budget the layer uses at that share
  of physical RAM, with a 6,400 MiB floor. If `VICTORY_VRAM_BUDGET_MB` is also set, the lower value
  wins.
- **`VICTORY_CARD_STD_BW=0`.** Keeps big game buffers in `XMEM_STD_BW` (CPU-bandwidth) memory out of
  VRAM. It's off by default and not in the preset, because only 75 buffers (4 MB) qualify. Each
  start logs host copies by bandwidth class.
- **`scripts\warm-saves.ps1`** (opt-in). Warms the shader and pipeline cache by playing several
  saves in turn:
  - each save is a fresh copy in its own step folder;
  - it waits for free RAM before each step and stops if it doesn't come back;
  - it closes the game with `SC_CLOSE`;
  - it writes per-step memory to a CSV.
- **Diagnostics.**
  - `VICTORY_XMEM_BREAKDOWN=1` reports the game's memory against the layer's and the driver's.
  - In diagnostics builds only: `VICTORY_WC_TRACE=1` traces write-combined memory over time, and
    `VICTORY_MI_COLLECT=1` runs a mimalloc collect test.
  - In the source only: `examples/burst_probe.rs` and `examples/allocator_reuse.rs`.
- **Release-folder support.** `Play-LowMemory.cmd` and `play-foxhound.ps1` use a `victory.exe`
  beside them when there is no `target\`.

## Key findings and benchmarks

Test setup: 70 % save, RTX 5080 16 GB, 32 GB RAM, Series X, 1440p, DLSS Quality, frame generation
off. 3 baseline passes and 4 `--low-memory` passes; medians across passes, peaks from the worst
pass.

| | Baseline (memory stack) | `--low-memory` | Change |
|---|---|---|---|
| Private commit, median | 29.4 GB | 25.6 GB | **−3.8 GB** |
| Private commit, peak | 31.4 GB | 28.0 GB | **−3.4 GB** |
| VRAM, median | 11.8 GB | 8.6 GB | **−3.2 GB** |
| VRAM, peak | 12.4 GB | 9.0 GB | **−3.4 GB** |
| Median fps | 20.1 | 24.2 | no regression* |
| Device losses / panics / errors | 0 / 0 / 0 | 0 / 0 / 0 | |

\* Unattended starts land on different scenes (the low-memory passes drew fewer draws per frame),
so read this as "no loss", not as a speed-up.

- **The ~12.2 GB of "write-combined D3D12 memory" is WDDM mirroring VRAM into commit.** Windows
  charges every byte of VRAM a process holds to its write-combined private commit, 1:1. That pool
  is ~11 GB of VRAM plus ~1.1 GB of real upload buffers, and only ~1.4 GB of it is ever in RAM.
  Every byte of VRAM saved is a byte of commit saved.
- **A 6.3 GB cap (what 16 GB PCs get) held up:** 23.7 GB commit, 6.8 GB VRAM, ~22–23 fps. A
  4.8 GB cap fell to ~13 fps, hence the floor.
- **Next target for physical RAM:** the host copies of game memory (5.5–6.2 GB resident). The
  memory windows in them overlap by ~2.3 GB.

## Known caveats

- The preset cuts private commit and VRAM, which keeps you off the page file, but not working set
  or physical RAM. Free-RAM lows still dipped to 0.12–0.37 GB on 32 GB.
- Texture sharpness under tight VRAM caps hasn't been checked by eye across scenes yet.
- Frame generation 2X still showed multi-second worst-frame stalls in test passes (3.1 s and 5.0 s,
  one pass each, with and without the preset).
- A 16 GB PC was only emulated, by capping VRAM on a 32 GB PC.
- **Character heads and faces are partly missing (some show, some don't).** Unfixed and under
  investigation; this release doesn't change the drawing code.
