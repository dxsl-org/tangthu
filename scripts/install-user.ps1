<#
.SYNOPSIS
    Install Tàng thư (`tangthu-app.exe`, `tangthu-daemon.exe`, `tangthu.exe`) into
    `%LOCALAPPDATA%\TangThu\`, create the Windows Start Menu shortcut `Tàng thư.lnk`,
    initialize `%LOCALAPPDATA%\tangthu\vault`, and add `%LOCALAPPDATA%\TangThu` to User PATH.
#>
[CmdletBinding()]
param(
    [string]$InstallDir = $(Join-Path $env:LOCALAPPDATA "TangThu"),
    [switch]$NoPath
)

$ErrorActionPreference = "Stop"
Set-StrictMode -Version Latest

$SourceCli = Join-Path $PSScriptRoot "tangthu.exe"
$SourceDir = $PSScriptRoot
if (-not (Test-Path $SourceCli)) {
    $RepoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path
    $SourceCli = Join-Path $RepoRoot "target\release\tangthu.exe"
    $SourceDir = Join-Path $RepoRoot "target\release"
}
if (-not (Test-Path $SourceCli)) {
    throw "Could not locate tangthu.exe beside install-user.ps1 or in target\release\."
}

New-Item -ItemType Directory -Path $InstallDir -Force | Out-Null

foreach ($bin in @("tangthu-app.exe", "tangthu-daemon.exe", "tangthu.exe")) {
    $src = Join-Path $SourceDir $bin
    if (Test-Path $src) {
        Copy-Item -Path $src -Destination (Join-Path $InstallDir $bin) -Force
    }
}
foreach ($doc in @("LICENSE")) {
    $src = Join-Path $PSScriptRoot $doc
    if (-not (Test-Path $src)) {
        $src = Join-Path (Resolve-Path (Join-Path $PSScriptRoot "..")).Path $doc
    }
    if (Test-Path $src) {
        Copy-Item -Path $src -Destination (Join-Path $InstallDir $doc) -Force
    }
}

$InstalledCli = Join-Path $InstallDir "tangthu.exe"
& $InstalledCli install-user
if ($LASTEXITCODE -ne 0) {
    throw "tangthu.exe install-user failed (exit $LASTEXITCODE)"
}

if (-not $NoPath) {
    $userPath = [Environment]::GetEnvironmentVariable("Path", "User")
    $entries = @()
    if ($userPath) { $entries = $userPath.Split(";", [System.StringSplitOptions]::RemoveEmptyEntries) }
    $already = $entries | Where-Object { $_.TrimEnd("\") -ieq $InstallDir.TrimEnd("\") }
    if (-not $already) {
        $newPath = if ($userPath) { "$userPath;$InstallDir" } else { $InstallDir }
        [Environment]::SetEnvironmentVariable("Path", $newPath, "User")
        Write-Host "==> Added $InstallDir to User PATH." -ForegroundColor Gray
    }
}

Write-Host "==> Installed Tàng thư to $InstallDir" -ForegroundColor Green
