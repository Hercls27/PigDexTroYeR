@echo off
setlocal
rem 1080p native: scene 1280x720 -> picture 1920x1080
rem Usage: 1080p-nativo.cmd [exe] [extra victory args]   (or set VICTORY_TITLE)
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0play.ps1" -Profile 1080p -Upscaler native %*
endlocal
