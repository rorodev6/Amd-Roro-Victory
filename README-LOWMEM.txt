Amd Roro Victory daily-driver-lowmem: the --low-memory preset
==========================================================

What this is
------------
The daily-driver-lowmem branch, built with:
  cargo build --locked --profile fast -p victory --features mimalloc
(the release bundle victory-stas.zip has that victory.exe; the source archive
victory-stas-src.zip has the tree to build it). It is the daily-driver build
(Series X profile, 2560x1440, DLSS Quality, frame generation ready) plus a
low-memory preset for PCs with 16 GB of RAM or 8-12 GB cards, and 32 GB PCs
that stream a lot. Nothing changes unless you start it with --low-memory (or
Play-LowMemory.cmd).

No game files, saves, NVIDIA or Microsoft files are in either archive. The
source keeps one file of format data, the BCPack tables
(crates\victory-formats\src\bcpack-tables.bin), as upstream does
(docs\asset-policy.md); the licence does not cover it.


What --low-memory does
----------------------
1. The memory stack (same as --memory-stack): command allocators renewed every
   30 s, one pool of preludes, indirect budgets packed, title-memory windows on a
   256 KiB grid with tails.
2. VICTORY_VRAM_BUDGET_RAM_PERCENT=30: the layer treats at most 30 % of your PC's
   RAM as its graphics-memory budget, and never less than 6,400 MiB (and never
   more than what Windows gives it). On 32 GB that is about 9.5 GB; on 16 GB it
   is 6.25 GB. The texture queue, the card copies of the game's buffers and the
   room kept for render targets are all sized from that budget.

Why limiting VRAM saves *commit*: Windows charges every byte of graphics memory
a process holds to that process's commit as well (it keeps room to move it
out to system memory). Measured on an RTX 5080: 1,000 card buffers of 1 MiB
added 1,000 MB of write-combined private commit; sixteen 64 MiB texture heaps
added 1,024 MB. The ~12 GB of "write-combined D3D12 system memory" seen on the
heavy 70 % save is that mirror of ~11 GB of VRAM plus ~1.1 GB of real upload
buffers. Only ~1.4 GB of it is ever in RAM. So less VRAM held = less commit
taken (what a 16 GB PC with a modest page file runs out of first), but it does
not free much *physical* RAM.

What uses physical RAM instead: about 5.5-6.2 GB of host copies of the game's
memory (the "windows" over game memory overlap by about 2.3 GB), mimalloc about
2.5 GB, and about 4 GB of large blocks that belong to the graphics driver. The
preset does not shrink those.

VICTORY_CARD_STD_BW (not in the preset): =0 keeps big game buffers that the
game asked for at standard (CPU) bandwidth out of graphics memory. On this
game that is 75 buffers, 4 MB, so it does nothing useful; it is there for
experiments. Each start logs how the game's buffers split by bandwidth class.


Measured (70 % save, RTX 5080 16 GB, 32 GB RAM, Series X 1440p, DLSS Quality)
-------------------------------------------------------------------------
Median of passes (peaks and lows: worst pass). fps from PresentMon at minute
2-3, with bursts of presents under 2 ms folded into the next frame.

                              baseline     --low-memory   6.3 GB cap     baseline     --low-memory
                              (mem stack)  (30 %)         (= 16 GB PC)   + FG 2X      + FG 2X
passes                        3            4              2              1            1
private commit median / peak  29.4 / 31.4  25.6 / 28.0    23.7 / 26.0    29.7 / 31.3  24.8 / 26.0 GB
working set median            21.3         20.5           22.1           21.3         21.2 GB
VRAM median / peak            11.8 / 12.4  8.6 / 9.0      6.8 / 6.9      11.2 / 11.4  8.0 / 8.1 GB
shared GPU memory median      7.1          6.4            6.6            7.8          6.4 GB
free RAM minute 3 / lowest    1.9 / 0.37   2.5 / 0.12     2.5 / 0.48     1.4 / 0.60   2.7 / 0.87 GB
fps median / p90 / 1 % low    20 / 27 / 3.5  24 / 32 / 4.7  23 / 30 / 5.1  24 / 30 / 1.7  24 / 34 / 0.6
worst frame                   1,338 ms     630 ms         1,365 ms       3,131 ms     4,963 ms
device losses/panics/errors   0            0              0              0            0

A 4.8 GB cap (what 30 % alone would give a 16 GB PC) fell to 13 fps: that is
why the 6,400 MiB floor exists.


Caveats
-------
- Free-RAM lows did NOT improve, and working set barely moved: the preset cuts
  commit and VRAM, not resident RAM.
- fps "gains" are not a speed-up claim: unattended starts land on different
  scenes (fewer draws in the low-memory passes). Read it as "no loss".
- Texture sharpness was not checked visually. With a smaller budget more
  textures wait for room; look at distant detail the first time you play.
- Frame generation 2X: one pass each, and both had multi-second stalls
  (3.1 s and 5.0 s worst frames). Not enough to judge stutter.
- A 16 GB PC was only emulated (by capping VRAM on a 32 GB PC), not tested.
- Character heads / faces are partly missing (some show, some don't): unfixed,
  under investigation. This release does not change the drawing code.
- VICTORY_DSTORAGE_IO=direct and VICTORY_WINDOW_KB=64 + VICTORY_WINDOWS_BAR_MB
  (both off by default) were tried on top of --low-memory, but the passes were
  interrupted before a full comparison: no result to report.


How to run
----------
1. Put this folder next to your game folder, or set VICTORY_GAME_EXE to your
   game_scarlett_master.exe.
2. Once: Get-NVIDIA-DLSS.cmd (downloads NVIDIA's DLSS / frame-generation files
   into nvidia-sdk\ here; without them the game uses its own upscaling).
   victory.exe fetches Microsoft's D3D12 runtime into D3D12\ by itself.
3. Play-LowMemory.cmd              (extra options go through:
   Play-LowMemory.cmd --framegen 2)
   or:  victory.exe play <path to game_scarlett_master.exe> --res 1440 --dlss quality --low-memory
   or:  powershell -File scripts\play-foxhound.ps1 -Exe <game exe> -LowMemory
4. Tuning (any start):  --set VICTORY_VRAM_BUDGET_RAM_PERCENT=40   milder
                        --set VICTORY_VRAM_BUDGET_RAM_PERCENT=20   more saving (6.3 GB on 32 GB;
                                                                   textures wait more)
   The F3 menu's saved switches and --set go over the preset; restarts from the
   menu keep --low-memory.

Saves, caches, settings and logs are your normal ones (%LOCALAPPDATA%\victory).


Optional: a working-set ceiling for 16 GB PCs (VICTORY_WORKING_SET_MB)
------------------------------------------------------------------------
Off by default and NOT part of --low-memory. --set VICTORY_WORKING_SET_MB=<n>
(1024 or more) sets a hard ceiling on the game's working set before it starts:
past it Windows trims the game's own pages (to standby / compressed memory,
from where they come back without a disk read while they last) instead of
the rest of the PC's. From SmokinDoinksInAmish, measured there on a 16 GB
laptop (RTX 3050 6 GB, Series S): with no ceiling free RAM ran out before
the world loaded; with 4,500 MB the world ran for minutes, at 0.7-1.5 s a
frame. It is for getting through on 16 GB, not for speed.

  16 GB PC:  Play-LowMemory.cmd --set VICTORY_WORKING_SET_MB=4500
  32 GB PC:  leave it off (the 70 % save holds about 21 GB of working set;
             a ceiling below that only adds paging)

The start says "working set ceiling <n> MB: set" (or why not).


Which binary ran
----------------
Play-LowMemory.cmd and scripts\play-foxhound.ps1 print victory.exe's SHA-256
before the start (play-foxhound.ps1 also writes it into its log), so a report
can be tied to the exact build.


Optional: warming several saves (scripts\warm-saves.ps1)
---------------------------------------------------------
Plays each save in turn for a while (unattended), sharing only the cache, so
later starts have their pipelines made already. Each save is copied fresh into
a step folder of its own (autosaves never reach your saves); it waits for
-MinFreeGB of free RAM (6) before each step and stops if it does not come back;
it closes the game the way its close box does.

  powershell -File scripts\warm-saves.ps1 -Exe <game exe> -CacheDir <cache folder> `
      -WorkDir <scratch folder> -Saves <save folder 1>, <save folder 2>

A save folder holds the title folder (7952987A\saves\...). Your own cache
(%LOCALAPPDATA%\victory\cache) is refused unless you add -AllowDefaultCache.

What it gave on three saves (plus one again): the first step after a new
build re-made the pipeline library (1,295 pipelines; 14 fps while they were
made); the following saves added only 21 and 7 and made none while playing,
and a save played again ran as on its first visit. So: worth one run after a
new build or driver; more saves add little. Each step peaked at 24-26 GB
private commit and 7.9-8.5 GB VRAM, and free RAM came back between steps.
