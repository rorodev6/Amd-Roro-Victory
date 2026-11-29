@echo off
setlocal
if not defined VICTORY_GAME_EXE set "VICTORY_GAME_EXE=%~dp0..\GTA6\game_scarlett_master.exe"
set "RoroVictoryExe=%~dp0target\fast\victory.exe"
if not exist "%RoroVictoryExe%" (
  echo Build first: cargo build --locked --profile fast -p victory --features mimalloc
  exit /b 2
)
if not exist "%VICTORY_GAME_EXE%" (
  echo Set VICTORY_GAME_EXE to the full path to game_scarlett_master.exe.
  exit /b 2
)
set "VICTORY_FULLSCREEN=1"
"%RoroVictoryExe%" play "%VICTORY_GAME_EXE%" --series-s --low-memory --dlss off --no-framegen-ready --fps 30 %*
exit /b %errorlevel%
