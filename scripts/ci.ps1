$ErrorActionPreference = "Stop"

# v0.1 CI. Run from projects/software/metro.
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --locked
cargo test -p metro-core --features fault --locked

if (Get-Command cargo-deny -ErrorAction SilentlyContinue) {
    cargo deny check
} else {
    Write-Output "cargo-deny not installed; skipped"
}
