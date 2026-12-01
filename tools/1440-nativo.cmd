@echo off
setlocal
rem 1440 native: scene 2560x1440 -> picture 2560x1440 (1:1)
rem Usage: 1440-nativo.cmd [exe] [extra victory args]   (or set VICTORY_TITLE)
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0play.ps1" -Profile 1440 -Upscaler native %*
endlocal
