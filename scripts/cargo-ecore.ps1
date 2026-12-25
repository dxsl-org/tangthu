# Runs cargo at Idle priority on Windows with CARGO_TARGET_DIR pinned inside ./target at the repository root.
param(
    [Parameter(ValueFromRemainingArguments = $true)]
    [string[]]$CargoArgs
)

$ErrorActionPreference = "Stop"
$RepoRoot = Split-Path -Parent $PSScriptRoot
$TargetDir = Join-Path $RepoRoot "target"

$env:CARGO_TARGET_DIR = $TargetDir
$env:CARGO_BUILD_BUILD_DIR = $TargetDir

$psi = [System.Diagnostics.ProcessStartInfo]::new()
$psi.FileName = "cargo"
$psi.WorkingDirectory = $RepoRoot
$psi.UseShellExecute = $false
foreach ($arg in $CargoArgs) {
    $null = $psi.ArgumentList.Add($arg)
}

$proc = [System.Diagnostics.Process]::new()
$proc.StartInfo = $psi
$null = $proc.Start()
try {
    $proc.PriorityClass = [System.Diagnostics.ProcessPriorityClass]::Idle
} catch {
    # Process may have already exited on fast commands.
}
$proc.WaitForExit()
exit $proc.ExitCode
