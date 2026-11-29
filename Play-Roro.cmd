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

if not defined VICTORY_GAME_EXE if exist "%~dp0roro-game-path.txt" set /p "VICTORY_GAME_EXE="<"%~dp0roro-game-path.txt"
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
set "VICTORY_FULLSCREEN=1"
"%RoroVictoryExe%" play "%VICTORY_GAME_EXE%" --series-s --low-memory --dlss off --no-framegen-ready --fps 120 %*
set "RoroExitCode=%errorlevel%"
if not "%RoroExitCode%"=="0" (
  echo.
  echo Victory stopped with exit code %RoroExitCode%. See the messages above.
  pause
)
exit /b %RoroExitCode%

:missing_game
echo.
echo Could not find game_scarlett_master.exe at "!VICTORY_GAME_EXE!".
pause
exit /b 2
