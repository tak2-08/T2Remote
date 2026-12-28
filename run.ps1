# Developer helper: build and start.
# Usage:  .\run.ps1            build and start
#         .\run.ps1 --dev      also serve the tablet app on 127.0.0.1:8481
Set-Location $PSScriptRoot
cargo build --release
if ($LASTEXITCODE -eq 0) {
    $target = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { 'target' }
    & (Join-Path $target 'release\t2remote.exe') @args
}
