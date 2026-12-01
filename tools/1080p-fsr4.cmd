@echo off
setlocal
rem WARNING: FSR 4 runs emulated on RDNA 2 (no hardware support): heavy, and may show
rem rectangles of RGB noise inside the scene (unresolved). 1440p/4K are the worst cases.
rem Needs a FidelityFX upscaler DLL (modified 4.1.1b or official 4.1.2), set VICTORY_FSR4_DIR.
rem No DLL is shipped with this repo: get your own copy. The artifact above is unresolved.
rem 1080p with PC FSR 4: scene 1280x720 -> picture 1920x1080
rem Usage: 1080p-fsr4.cmd [exe] [extra victory args]   (or set VICTORY_TITLE)
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0play.ps1" -Profile 1080p -Upscaler fsr4 %*
endlocal
