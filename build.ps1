param([switch]$Diag)
$e = if ($Diag) { @('--profile','diag','-p','victory','--features','diagnostics') } else { @('--release','-p','victory') }
cargo build @e
