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

wsl.exe -d $Distro -e bash -lc "cd '$wslPath' && export CARGO_TARGET_DIR='$TargetDir' && rustup toolchain install 1.80 --profile minimal >/dev/null 2>&1 || true; cargo test --workspace --locked"
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

wsl.exe -d $Distro -e bash -lc "cd '$wslPath' && export CARGO_TARGET_DIR='$TargetDir' && cargo test -p metro-core --features fault --locked"
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

wsl.exe -d $Distro -e bash -lc "cd '$wslPath' && export CARGO_TARGET_DIR='$TargetDir' && cargo clippy --workspace --all-targets -- -D warnings"
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

# D5: fault hooks must not be linked into the release binary.
wsl.exe -d $Distro -e bash -lc "cd '$wslPath' && export CARGO_TARGET_DIR='$TargetDir' && sh scripts/check-no-fault.sh"
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

# R10: deterministic decode fuzz (1M iterations).
wsl.exe -d $Distro -e bash -lc "cd '$wslPath' && export CARGO_TARGET_DIR='$TargetDir' && cargo run --release -p metro-fuzz --locked -- 1000000"
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

# v0.3 performance regression gate (smoke, 2k files).
wsl.exe -d $Distro -e bash -lc "cd '$wslPath' && export CARGO_TARGET_DIR='$TargetDir' && sh scripts/perf-gate.sh 2000"
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

# Layer-aware verification (behaviour + adversarial + invariants + crash).
wsl.exe -d $Distro -e bash -lc "cd '$wslPath' && python3 verify/run.py run --spec v0.1-base --bin '$TargetDir/release/metro' --out '$TargetDir/verify-v01' --strict"
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

wsl.exe -d $Distro -e bash -lc "cd '$wslPath' && python3 verify/run.py run --spec v0.2-line --bin '$TargetDir/release/metro' --out '$TargetDir/verify-v02' --strict"
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

wsl.exe -d $Distro -e bash -lc "cd '$wslPath' && python3 verify/run.py run --spec v0.2-line-extreme --bin '$TargetDir/release/metro' --out '$TargetDir/verify-extreme' --strict"
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

wsl.exe -d $Distro -e bash -lc "cd '$wslPath' && python3 verify/run.py run --spec v0.3-storage --bin '$TargetDir/release/metro' --out '$TargetDir/verify-storage' --strict"
exit $LASTEXITCODE
