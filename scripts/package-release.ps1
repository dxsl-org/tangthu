<#
.SYNOPSIS
    Build, standalone smoke-test, and package the release archive of Tàng thư for Windows x86_64.
#>
[CmdletBinding()]
param(
    [string]$Version = "0.1.0"
)

$ErrorActionPreference = "Stop"
Set-StrictMode -Version Latest

$Root = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path
$CargoWrapper = Join-Path $Root "scripts\cargo-ecore.ps1"

Write-Host "==> Building Tàng thư binaries (--release)..." -ForegroundColor Cyan
& $CargoWrapper build --release --bins
if ($LASTEXITCODE -ne 0) { throw "cargo build --release --bins failed (exit $LASTEXITCODE)" }

$BinNames = @("tangthu-app.exe", "tangthu-daemon.exe", "tangthu.exe")
foreach ($b in $BinNames) {
    $p = Join-Path $Root "target\release\$b"
    if (-not (Test-Path $p)) { throw "Missing built binary: $p" }
}

# Standalone smoke test in an isolated temp vault
$SmokeDir = Join-Path $env:TEMP ("tangthu-smoke-" + [guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Path $SmokeDir -Force | Out-Null
try {
    $CliExe = Join-Path $Root "target\release\tangthu.exe"
    Write-Host "==> Running standalone temp-vault smoke test..." -ForegroundColor Cyan
    $statusOut = & $CliExe --vault $SmokeDir status
    if ($LASTEXITCODE -ne 0) { throw "smoke status failed (exit $LASTEXITCODE)" }
    if (($statusOut -join "`n") -notmatch '"ipc_api_version":\s*1') {
        throw "unexpected smoke status output: $statusOut"
    }
    Write-Host "    Standalone smoke test passed." -ForegroundColor Green
} finally {
    Remove-Item -Path $SmokeDir -Recurse -Force -ErrorAction SilentlyContinue
}

# Stage release archive
$DistDir = Join-Path $Root "target\release\dist"
$StageDir = Join-Path $DistDir "stage"
Remove-Item -Path $StageDir -Recurse -Force -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Path $StageDir -Force | Out-Null

foreach ($b in $BinNames) {
    Copy-Item (Join-Path $Root "target\release\$b") (Join-Path $StageDir $b)
}
Copy-Item (Join-Path $Root "scripts\install-user.ps1") (Join-Path $StageDir "install-user.ps1")
if (Test-Path (Join-Path $Root "LICENSE")) {
    Copy-Item (Join-Path $Root "LICENSE") (Join-Path $StageDir "LICENSE")
}

$ZipName = "tangthu-$Version-windows-x86_64.zip"
$ZipPath = Join-Path $DistDir $ZipName
Remove-Item -Path $ZipPath -Force -ErrorAction SilentlyContinue
Compress-Archive -Path (Join-Path $StageDir "*") -DestinationPath $ZipPath -CompressionLevel Optimal
Remove-Item -Path $StageDir -Recurse -Force

$Hash = (Get-FileHash -Path $ZipPath -Algorithm SHA256).Hash.ToLowerInvariant()
$SumsPath = Join-Path $DistDir "SHA256SUMS.txt"
[System.IO.File]::WriteAllText($SumsPath, "$Hash  $ZipName`n", (New-Object System.Text.UTF8Encoding($false)))

$SizeMb = [math]::Round((Get-Item $ZipPath).Length / 1MB, 2)
Write-Host "==> Packaged $ZipPath ($SizeMb MB)" -ForegroundColor Green
Write-Host "    SHA256: $Hash" -ForegroundColor Gray
