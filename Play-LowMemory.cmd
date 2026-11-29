@echo off
rem low-memory: as Play-DailyDriver.cmd (Series X, 2560x1440, DLSS Quality, frame generation ready), with
rem --low-memory: the memory stack, and the card's memory taken as the budget at most 30 % of the PC's
rem memory, never under 6400 MiB (each byte of it is charged to the process's commit too). For 16 GB PCs,
rem 8-12 GB cards, and 32 GB PCs streaming a lot. Your own save and cache (%LOCALAPPDATA%\victory).
rem victory.exe: target\fast\ of the repository (build once: cargo build --locked --profile fast -p victory
rem --features mimalloc), or beside this file in a release folder.
rem Extra options go through, e.g.  Play-LowMemory.cmd --framegen 2
setlocal
if not defined VICTORY_GAME_EXE set "VICTORY_GAME_EXE=%~dp0..\GTA6\game_scarlett_master.exe"
set "VICTORY_EXE=%~dp0target\fast\victory.exe"
if not exist "%VICTORY_EXE%" set "VICTORY_EXE=%~dp0victory.exe"
if not exist "%VICTORY_EXE%" (
  echo No victory.exe: cargo build --locked --profile fast -p victory --features mimalloc
  pause
  exit /b 2
)
if not exist "%VICTORY_GAME_EXE%" (
  echo No game at "%VICTORY_GAME_EXE%": set VICTORY_GAME_EXE to your game_scarlett_master.exe first.
  pause
  exit /b 2
)
rem Which binary this run is: its SHA-256, shown before the start.
for /f "usebackq delims=" %%h in (`powershell -NoProfile -Command "(Get-FileHash -LiteralPath $env:VICTORY_EXE -Algorithm SHA256).Hash"`) do set "VICTORY_EXE_SHA256=%%h"
echo victory.exe SHA-256: %VICTORY_EXE_SHA256%
set "VICTORY_STREAMLINE_DIR=%~dp0nvidia-sdk\Streamline\bin\x64"
"%VICTORY_EXE%" play "%VICTORY_GAME_EXE%" --res 1440 --dlss quality --low-memory %*
exit /b %errorlevel%
