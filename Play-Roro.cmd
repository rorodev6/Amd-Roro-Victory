@echo off
setlocal DisableDelayedExpansion

set "RoroVictoryExe=%~dp0target\fast\victory.exe"
if not exist "%RoroVictoryExe%" set "RoroVictoryExe=%~dp0victory.exe"
if not exist "%RoroVictoryExe%" (
  echo victory.exe was not found. If you downloaded the source ZIP, build it first:
  echo cargo build --locked --profile fast -p victory --features mimalloc
  pause
  exit /b 2
)
set "RoroWindowLauncher=%~dp0target\fast\victory-window-launcher.exe"
if not exist "%RoroWindowLauncher%" set "RoroWindowLauncher=%~dp0victory-window-launcher.exe"
if not exist "%RoroWindowLauncher%" (
  echo victory-window-launcher.exe was not found. Build Victory first:
  echo cargo build --locked --profile fast -p victory --features mimalloc
  pause
  exit /b 2
)

if not defined VICTORY_GAME_EXE if exist "%~dp0roro-game-path.txt" set /p "VICTORY_GAME_EXE="<"%~dp0roro-game-path.txt"
if not defined VICTORY_GAME_EXE if exist "%~dp0..\..\game\game_scarlett_master.exe" set "VICTORY_GAME_EXE=%~dp0..\..\game\game_scarlett_master.exe"
if not defined VICTORY_GAME_EXE if exist "%~dp0..\GTA6\game_scarlett_master.exe" set "VICTORY_GAME_EXE=%~dp0..\GTA6\game_scarlett_master.exe"
if not defined VICTORY_GAME_EXE (
  echo Paste the game folder or the full path to game_scarlett_master.exe.
  set /p "VICTORY_GAME_EXE=Game path: "
)

setlocal EnableDelayedExpansion
set "VICTORY_GAME_EXE=!VICTORY_GAME_EXE:"=!"
if defined VICTORY_GAME_EXE if exist "!VICTORY_GAME_EXE!\game_scarlett_master.exe" set "VICTORY_GAME_EXE=!VICTORY_GAME_EXE!\game_scarlett_master.exe"
if not defined VICTORY_GAME_EXE goto missing_game
if not exist "!VICTORY_GAME_EXE!" goto missing_game
for %%I in ("!VICTORY_GAME_EXE!") do if /i not "%%~nxI"=="game_scarlett_master.exe" goto missing_game

setlocal DisableDelayedExpansion
rem Keep runtime data beside the game when this checkout is under gta_6\work.
if not defined VICTORY_HOME if exist "%~dp0..\..\runtime-tests\victory-roro\" for %%I in ("%~dp0..\..\runtime-tests\victory-roro") do set "VICTORY_HOME=%%~fI"
set "VICTORY_FULLSCREEN=1"
"%RoroWindowLauncher%" play "%VICTORY_GAME_EXE%" --series-s --low-memory --dlss off --no-framegen-ready --fps 30 %*
exit /b %errorlevel%

:missing_game
echo.
echo Could not find game_scarlett_master.exe at "!VICTORY_GAME_EXE!".
pause
exit /b 2
