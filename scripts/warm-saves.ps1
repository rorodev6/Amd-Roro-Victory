# Opt-in: warms the shader cache and pipeline library by playing several saves one after the other, each
# for a while in the world, so that later starts find more of what they need already made. Nothing else
# changes: `victory play` and Play-LowMemory.cmd start one game as before; this only runs them in turn.
#
#   .\scripts\warm-saves.ps1 -Exe 'D:\MyDump\game_scarlett_master.exe' -CacheDir D:\victory-warm\cache `
#       -WorkDir D:\victory-warm\steps -Saves D:\saves\save-a, D:\saves\save-b
#
# Each entry of -Saves is a folder holding a title folder (for example 7952987A\saves\...), as the data folder
# of a run does. For every step that folder is copied afresh into a step folder of its own under -WorkDir, and
# that step's game, logs and menu settings live there alone: what the game writes (autosaves) never reaches
# another save, the originals, or your own data. Only -CacheDir is shared between steps: that is what is warmed.
#
# Safety: before each step the PC's free memory is checked; under -MinFreeGB it waits up to -WaitFreeS seconds
# for it to come back, and else stops (no step is started on a PC that is short of memory). A step that never
# reaches the world in -MaxWaitS is closed and the run goes on. The game is closed with WM_SYSCOMMAND/SC_CLOSE
# (as its window's close box does), and given up to 240 s to exit before it is ended.
#
# Your own cache and data (%LOCALAPPDATA%\victory) are refused for -CacheDir and -WorkDir unless
# -AllowDefaultCache is given: then -CacheDir may be your own cache folder, which is the point of warming it.
#
# Each step writes a line to warm-steps.csv in -WorkDir: free memory before and after, private commit, working
# set and the card's memory (peak in the world), shared GPU memory, the lowest free memory, and the pipelines
# the log says were made and loaded. memory-<n>.csv beside it has the samples (every 2 s).
param(
    [Parameter(Mandatory)][string]$Exe,
    [Parameter(Mandatory)][string]$CacheDir,
    [Parameter(Mandatory)][string]$WorkDir,
    [Parameter(Mandatory)][string[]]$Saves,
    # victory.exe: beside this folder's parent (a release folder), else target\fast of the repository.
    [string]$Victory = '',
    # NVIDIA's Streamline files (DLSS, frame generation); default: nvidia-sdk beside victory.exe or the repository.
    [string]$StreamlineDir = '',
    # Seconds in the world per step.
    [int]$InWorldS = 150,
    [double]$MinFreeGB = 6,
    [int]$WaitFreeS = 180,
    [int]$MaxWaitS = 1500,
    # The low-memory preset (on unless -NoLowMemory) and any other options for `victory play`.
    [switch]$NoLowMemory,
    [string[]]$Extra = @(),
    [switch]$AllowDefaultCache
)
$ErrorActionPreference = 'Stop'
$here = Split-Path $PSScriptRoot -Parent
if (-not $Victory) {
    $Victory = @((Join-Path $here 'victory.exe'), (Join-Path $here 'target\fast\victory.exe')) | Where-Object { Test-Path $_ } | Select-Object -First 1
}
if (-not $Victory -or -not (Test-Path $Victory)) { throw "no victory.exe (give -Victory)" }
if (-not $StreamlineDir) {
    $StreamlineDir = @((Join-Path (Split-Path $Victory) 'nvidia-sdk\Streamline\bin\x64'), (Join-Path $here 'nvidia-sdk\Streamline\bin\x64')) | Where-Object { Test-Path $_ } | Select-Object -First 1
}
if (-not (Test-Path $Exe)) { throw "no game at $Exe" }
$own = [IO.Path]::GetFullPath((Join-Path $env:LOCALAPPDATA 'victory')).TrimEnd('\') + '\'
function Full($p) { [IO.Path]::GetFullPath($p).TrimEnd('\') + '\' }
function Inside($p) { (Full $p).StartsWith($own, [StringComparison]::OrdinalIgnoreCase) }
if ((Inside $WorkDir) -or ((Inside $CacheDir) -and -not $AllowDefaultCache)) {
    throw "-CacheDir and -WorkDir must not be in %LOCALAPPDATA%\victory (for -CacheDir: unless -AllowDefaultCache)"
}
foreach ($s in $Saves) { if (-not (Test-Path $s -PathType Container)) { throw "no save folder $s" } ; if (Inside $s) { throw "save $s is in %LOCALAPPDATA%\victory: copy it out first" } }
New-Item -ItemType Directory -Force $WorkDir, $CacheDir | Out-Null

Add-Type -Namespace WarmSaves -Name W -MemberDefinition @'
[DllImport("user32.dll")] public static extern bool PostMessage(IntPtr h, uint m, IntPtr w, IntPtr l);
[DllImport("user32.dll")] public static extern bool EnumWindows(EnumProc cb, IntPtr p);
[DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
[DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h);
public delegate bool EnumProc(IntPtr h, IntPtr p);
'@
function Get-Windows([uint32]$procId) {
    $list = New-Object System.Collections.Generic.List[IntPtr]
    $cb = [WarmSaves.W+EnumProc]{ param($h,$p) $o=0; [void][WarmSaves.W]::GetWindowThreadProcessId($h,[ref]$o); if ($o -eq $procId -and [WarmSaves.W]::IsWindowVisible($h)) { $list.Add($h) }; $true }
    [void][WarmSaves.W]::EnumWindows($cb, [IntPtr]::Zero); $list
}
function Free-GB { (Get-CimInstance Win32_OperatingSystem).FreePhysicalMemory / 1MB }
function Close-Game([uint32]$procId) { foreach ($h in Get-Windows $procId) { [void][WarmSaves.W]::PostMessage($h, 0x0112, [IntPtr]0xF060, [IntPtr]::Zero) } }
$inv = [Globalization.CultureInfo]::InvariantCulture
function F($v) { [string]::Format($inv, '{0:F2}', $v) }
$steps = Join-Path $WorkDir 'warm-steps.csv'
if (-not (Test-Path $steps)) {
    'step,save,result,free_before_gb,free_after_gb,free_low_gb,inworld_after_s,private_peak_gb,ws_peak_gb,vram_peak_gb,shared_peak_gb,pipelines_made,pipelines_loaded,cache_mb_before,cache_mb_after' | Out-File $steps -Encoding ascii
}
function Cache-MB { (Get-ChildItem $CacheDir -Recurse -File -ErrorAction SilentlyContinue | Measure-Object Length -Sum).Sum / 1MB }

$n = 0
foreach ($save in $Saves) {
    $n++
    $name = Split-Path $save -Leaf
    if ($name -eq 'data') { $name = Split-Path (Split-Path $save -Parent) -Leaf }
    # Free memory first: wait for it, else stop.
    $t = Get-Date
    while ((Free-GB) -lt $MinFreeGB -and ((Get-Date) - $t).TotalSeconds -lt $WaitFreeS) { Start-Sleep 10 }
    $free0 = Free-GB
    if ($free0 -lt $MinFreeGB) {
        Write-Host ("step {0} {1}: {2:N1} GB free, under {3} GB: stopping" -f $n, $name, $free0, $MinFreeGB)
        "$n,$name,stopped-low-memory,$(F $free0),,,,,,,,,,," | Add-Content $steps
        break
    }
    $dir = Join-Path $WorkDir ("{0:D2}-{1}" -f $n, $name)
    if (Test-Path $dir) { Remove-Item -Recurse -Force $dir }
    New-Item -ItemType Directory -Force (Join-Path $dir 'home'), (Join-Path $dir 'data') | Out-Null
    Copy-Item -Recurse (Join-Path $save '*') (Join-Path $dir 'data')
    $cache0 = Cache-MB
    # This step's paths only (play keeps these from the environment); no other VICTORY_ switch comes from it.
    $env:VICTORY_HOME = Join-Path $dir 'home'
    $env:VICTORY_CACHE_DIR = $CacheDir
    $env:VICTORY_DATA_DIR = Join-Path $dir 'data'
    $env:VICTORY_GAME_DIR = Split-Path $Exe
    if ($StreamlineDir) { $env:VICTORY_STREAMLINE_DIR = $StreamlineDir }
    Remove-Item Env:VICTORY_CONFIG, Env:VICTORY_LOG -ErrorAction SilentlyContinue
    $cfg = & $Victory config 2>&1 | Out-String
    if (-not $AllowDefaultCache -and $cfg -match [regex]::Escape($own.TrimEnd('\'))) { throw "the configuration resolves into %LOCALAPPDATA%\victory" }
    $vargs = @('play', "`"$Exe`"", '--res', '1440', '--dlss', 'quality') + $(if ($NoLowMemory) { @('--memory-stack') } else { @('--low-memory') }) +
             @('--set', 'VICTORY_AUTO_A=75', '--set', 'VICTORY_WARMUP_RESTART=0') + $Extra
    Write-Host ("step {0} {1}: {2:N1} GB free, starting" -f $n, $name, $free0)
    $p = Start-Process $Victory -ArgumentList $vargs -PassThru -WorkingDirectory $dir -WindowStyle Minimized `
         -RedirectStandardOutput (Join-Path $dir 'stdout.txt') -RedirectStandardError (Join-Path $dir 'stderr.txt')
    $procId = [uint32]$p.Id; $t0 = Get-Date
    $mem = Join-Path $WorkDir "memory-$n.csv"
    'elapsed_s,inworld_s,draws,private_gb,ws_gb,vram_gb,shared_gb,free_gb' | Out-File $mem -Encoding ascii
    $inWorldAt = $null; $closedAt = $null; $log = $null; $pos = 0; $draws = 0; $result = 'ok'
    $peak = @{ private = 0.0; ws = 0.0; vram = 0.0; shared = 0.0 }; $low = $free0
    while (-not $p.HasExited) {
        if (-not $log) { $log = Get-ChildItem (Join-Path $dir 'home\logs\*.log') -ErrorAction SilentlyContinue | Sort-Object LastWriteTime | Select-Object -Last 1 }
        if ($log) {
            $fs = [IO.File]::Open($log.FullName, 'Open', 'Read', 'ReadWrite'); [void]$fs.Seek($pos, 'Begin')
            $sr = New-Object IO.StreamReader($fs); $text = $sr.ReadToEnd(); $pos = $fs.Position; $sr.Close()
            foreach ($m in [regex]::Matches($text, 'fps, [^\r\n]*?(\d+) draws/frame')) { $draws = [int]$m.Groups[1].Value }
        }
        $el = ((Get-Date) - $t0).TotalSeconds
        if (-not $inWorldAt -and $draws -gt 1000) { $inWorldAt = Get-Date }
        $iw = if ($inWorldAt) { ((Get-Date) - $inWorldAt).TotalSeconds } else { -1 }
        try { $proc = Get-Process -Id $procId -ErrorAction Stop } catch { break }
        $vram = 0; $shared = 0
        try {
            $c = Get-Counter "\GPU Process Memory(pid_$($procId)_*)\Dedicated Usage", "\GPU Process Memory(pid_$($procId)_*)\Shared Usage" -ErrorAction Stop
            foreach ($s in $c.CounterSamples) { if ($s.Path -match 'dedicated') { $vram += $s.CookedValue } else { $shared += $s.CookedValue } }
        } catch {}
        $free = Free-GB; $low = [math]::Min($low, $free)
        $priv = $proc.PrivateMemorySize64 / 1GB; $ws = $proc.WorkingSet64 / 1GB
        if ($inWorldAt) {
            $peak.private = [math]::Max($peak.private, $priv); $peak.ws = [math]::Max($peak.ws, $ws)
            $peak.vram = [math]::Max($peak.vram, $vram / 1GB); $peak.shared = [math]::Max($peak.shared, $shared / 1GB)
        }
        [string]::Format($inv, '{0:F0},{1:F0},{2},{3:F3},{4:F3},{5:F3},{6:F3},{7:F3}', $el, $iw, $draws, $priv, $ws, $vram / 1GB, $shared / 1GB, $free) | Add-Content $mem
        if (-not $closedAt -and -not $inWorldAt -and $el -gt $MaxWaitS) { $result = 'never-in-world'; Close-Game $procId; $closedAt = Get-Date }
        if (-not $closedAt -and $iw -ge $InWorldS) { Close-Game $procId; $closedAt = Get-Date }
        if ($closedAt -and ((Get-Date) - $closedAt).TotalSeconds -gt 240) { $result = 'ended-after-240s'; Stop-Process -Id $procId -Force; break }
        Start-Sleep -Milliseconds 2000
    }
    $p.WaitForExit(30000) | Out-Null
    if (-not $closedAt -and $result -eq 'ok') { $result = 'exited-early' }
    $made = ''; $loaded = ''
    if ($log) {
        $saved = Select-String -Path $log.FullName -Pattern 'host pipeline library saved .*made=(\d+) loaded=(\d+)' | Select-Object -Last 1
        if ($saved) { $made = $saved.Matches[0].Groups[1].Value; $loaded = $saved.Matches[0].Groups[2].Value }
        Copy-Item $log.FullName (Join-Path $WorkDir "victory-$n.log")
    }
    Start-Sleep 15   # let memory and the driver settle before the next step
    $free1 = Free-GB
    $iwAt = if ($inWorldAt) { [int]($inWorldAt - $t0).TotalSeconds } else { '' }
    "$n,$name,$result,$(F $free0),$(F $free1),$(F $low),$iwAt,$(F $peak.private),$(F $peak.ws),$(F $peak.vram),$(F $peak.shared),$made,$loaded,$([int]$cache0),$([int](Cache-MB))" | Add-Content $steps
    Write-Host ("step {0} {1}: {2}; peak private {3:N1} GB, card {4:N1} GB; lowest free {5:N1} GB" -f $n, $name, $result, $peak.private, $peak.vram, $low)
}
Write-Host "steps: $steps"
