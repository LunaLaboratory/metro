$ErrorActionPreference = "Stop"

# v0.1 CI. Run from projects/software/metro.
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --locked
cargo test -p metro-core --features fault --locked

# D5: fault hooks must not be linked into the release binary.
& "$PSScriptRoot\check-no-fault.ps1"

# R10: deterministic decode fuzz (1M iterations).
cargo run --release -p metro-fuzz --locked -- 1000000
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

if (Get-Command cargo-deny -ErrorAction SilentlyContinue) {
    cargo deny check
} else {
    Write-Output "cargo-deny not installed; skipped"
}
