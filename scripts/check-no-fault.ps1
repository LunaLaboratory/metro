$ErrorActionPreference = "Stop"

# D5: the release CLI must not link the fault-injection hooks.
# Run from projects/software/metro (or set CARGO_TARGET_DIR).
$targetDir = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { "target" }

cargo build --release -p metro-cli --locked
if ($LASTEXITCODE -ne 0) { throw "release build failed" }

$binary = Join-Path $targetDir "release/metro.exe"
if (-not (Test-Path $binary)) {
    $binary = Join-Path $targetDir "release/metro"
}
if (-not (Test-Path $binary)) { throw "release binary missing: $binary" }

$text = [System.Text.Encoding]::ASCII.GetString([System.IO.File]::ReadAllBytes($binary))
$needles = @(
    "object.before_rename",
    "object.after_rename",
    "atomic_write.before_rename",
    "atomic_write.after_rename",
    "atomic_replace.before_rename",
    "atomic_replace.after_rename",
    "ref.before_replace",
    "ref.after_replace",
    "index_next.before_write",
    "index_next.after_write",
    "index.before_apply",
    "index.after_apply"
)
foreach ($needle in $needles) {
    if ($text.Contains($needle)) {
        throw "fault hook leaked into the release binary: $needle"
    }
}

Write-Output "release binary has no fault hooks: $binary"
