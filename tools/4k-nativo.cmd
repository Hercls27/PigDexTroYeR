@echo off
setlocal
rem 4K native: scene 2560x1440 -> picture 3840x2160, title's own upscaler
rem Usage: 4k-nativo.cmd [exe] [extra victory args]   (or set VICTORY_TITLE)
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0play.ps1" -Profile 4k -Upscaler native %*
endlocal
