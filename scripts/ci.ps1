$ErrorActionPreference = "Stop"

# CI must run inside WSL2 Ubuntu (ext4) because /mnt 9p is not a supported
# repository filesystem. This wrapper delegates to scripts/ci-wsl.ps1 so there
# is exactly one implementation of the gates (scripts/ci.sh).
& "$PSScriptRoot/ci-wsl.ps1" @args
exit $LASTEXITCODE
