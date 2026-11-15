param(
    [string]$Distro = "Ubuntu-24.04",
    [string]$TargetDir = "/home/nekomakura/metro-target"
)
$ErrorActionPreference = "Stop"

$root = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path
if ($root -notmatch '^([A-Za-z]):\\(.*)$') {
    throw "unsupported path: $root"
}
$wslPath = "/mnt/" + $Matches[1].ToLower() + "/" + ($Matches[2] -replace '\\', '/')

Write-Output "WSL distro: $Distro"
Write-Output "source: $wslPath"
Write-Output "target: $TargetDir"

# Single source of truth: scripts/ci.sh runs every gate (fmt, clippy, tests,
# fault, no-fault, fuzz, perf gate, all verification specs, cargo-deny, audit).
wsl.exe -d $Distro -e bash -lc "cd '$wslPath' && export CARGO_TARGET_DIR='$TargetDir' && sh scripts/ci.sh"
exit $LASTEXITCODE
