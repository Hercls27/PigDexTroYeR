param(
  [Parameter(Mandatory = $true)][ValidateSet('4k','1440','1080to1440','1080p')][string]$Profile,
  [ValidateSet('native','fsr4')][string]$Upscaler = 'native',
  [string]$Exe = $env:VICTORY_TITLE,
  [string]$Fsr4Dir = $env:VICTORY_FSR4_DIR,
  [switch]$Unsigned,
  [Parameter(ValueFromRemainingArguments = $true)][string[]]$Rest
)
$root = Split-Path -Parent $PSScriptRoot
$victory = Join-Path $root 'target\release\victory.exe'
if (-not (Test-Path $victory)) {
  Write-Host "victory.exe not found at $victory" -ForegroundColor Yellow
  Write-Host 'build it first: cargo build --release -p victory' -ForegroundColor Yellow
  exit 1
}
if (-not $Exe) {
  Add-Type -AssemblyName System.Windows.Forms
  $dlg = New-Object System.Windows.Forms.OpenFileDialog
  $dlg.Title = 'Pick the title executable'
  $dlg.Filter = 'Executable (*.exe)|*.exe'
  if ($dlg.ShowDialog() -ne 'OK') { exit 1 }
  $Exe = $dlg.FileName
}
if (-not (Test-Path $Exe)) { Write-Host "executable not found: $Exe" -ForegroundColor Yellow; exit 1 }
$preset = switch ($Profile) { '4k' { @('--res','4k') } '1440' { @('--res','1440') } '1080to1440' { @('--res','1080to1440') } '1080p' { @('--series-s') } }
$sets = @('--set','VICTORY_VRAM_BUDGET_MB=12000','--set','VICTORY_TEXTURE_ROOM_PERCENT=95','--set','VICTORY_MEMORY_CARD_MB=1536','--set','VICTORY_CARD_ROOM_FOR_TARGETS_MB=2048')
$fsr = @()
if ($Upscaler -eq 'fsr4') {
  if (-not $Fsr4Dir) { Write-Host 'FSR 4 needs -Fsr4Dir (or VICTORY_FSR4_DIR): the folder with the FidelityFX upscaler DLLs' -ForegroundColor Yellow; exit 1 }
  $fsr = @('--set','VICTORY_FSR_PATH=1','--set','VICTORY_FSR4=1',"--set","VICTORY_FSR4_DIR=$Fsr4Dir")
  if ($Unsigned) { $fsr += @('--set','VICTORY_FSR4_UNSIGNED=1') }
}
$a = @($preset) + @('--dlss','off','--fg-type','auto','--fps','1000') + $sets + $fsr + $Rest
Write-Host "profile $Profile, upscaler $Upscaler -> $Exe" -ForegroundColor Cyan
& $victory play $Exe @a
