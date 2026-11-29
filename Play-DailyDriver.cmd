@echo off
rem daily-driver: Series X, 2560x1440, DLSS Quality, the memory stack, frame generation ready (F3: 2X-6X).
rem Your own save and cache (%LOCALAPPDATA%\victory); NVIDIA's files from this repository's nvidia-sdk.
rem Build once: cargo build --locked --profile fast -p victory --features mimalloc
rem Extra options go through, e.g.  Play-DailyDriver.cmd --framegen 3
setlocal
if not defined VICTORY_GAME_EXE set "VICTORY_GAME_EXE=%~dp0..\GTA6\game_scarlett_master.exe"
if not exist "%~dp0target\fast\victory.exe" (
  echo No target\fast\victory.exe: cargo build --locked --profile fast -p victory --features mimalloc
  pause
  exit /b 2
)
set "VICTORY_STREAMLINE_DIR=%~dp0nvidia-sdk\Streamline\bin\x64"
"%~dp0target\fast\victory.exe" play "%VICTORY_GAME_EXE%" --res 1440 --dlss quality --memory-stack %*
exit /b %errorlevel%
