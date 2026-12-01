@echo off
setlocal
rem 1080to1440 native: scene 1920x1080 -> picture 2560x1440
rem Usage: 1080to1440-nativo.cmd [exe] [extra victory args]   (or set VICTORY_TITLE)
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0play.ps1" -Profile 1080to1440 -Upscaler native %*
endlocal
