param(
  [Parameter(Mandatory = $true)][string]$Exe,
  [ValidateSet('4k','1440','1080to1440','1080p')][string]$Profile = '1440',
  [ValidateSet('native','fsr4')][string]$Upscaler = 'native',
  [string]$Fsr4Dir,
  [switch]$Unsigned,
  [string[]]$More,
  [string]$Victory = "$PSScriptRoot\target\release\victory.exe"
)
if (-not (Test-Path $Victory)) { throw "build first: cargo build --release -p victory ($Victory)" }
if (-not (Test-Path $Exe)) { throw "title executable not found: $Exe" }
$preset = switch ($Profile) { '4k' { @('--res','4k') } '1440' { @('--res','1440') } '1080to1440' { @('--res','1080to1440') } '1080p' { @('--series-s') } }
$sets = @('--set','VICTORY_VRAM_BUDGET_MB=12000','--set','VICTORY_TEXTURE_ROOM_PERCENT=95','--set','VICTORY_MEMORY_CARD_MB=1536','--set','VICTORY_CARD_ROOM_FOR_TARGETS_MB=2048')
$fsr = @()
if ($Upscaler -eq 'fsr4') {
  if (-not $Fsr4Dir) { throw '-Upscaler fsr4 needs -Fsr4Dir (folder with the FidelityFX upscaler DLLs)' }
  $fsr = @('--set','VICTORY_FSR_PATH=1','--set','VICTORY_FSR4=1',"--set","VICTORY_FSR4_DIR=$Fsr4Dir")
  if ($Unsigned) { $fsr += @('--set','VICTORY_FSR4_UNSIGNED=1') }
}
$args2 = @($preset) + @('--dlss','off','--fg-type','auto','--fps','1000') + $sets + $fsr + $More
& $Victory play $Exe @args2
