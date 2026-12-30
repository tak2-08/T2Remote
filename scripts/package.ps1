# Builds the release zip in dist\.
# Usage: .\scripts\package.ps1   (needs cargo on PATH)
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot
Set-Location $root
$version = (Select-String -Path Cargo.toml -Pattern '^version = "(.+)"').Matches[0].Groups[1].Value

# A self-contained .exe (no Visual C++ runtime to install) that does not carry
# the builder's folder names in its panic messages.
$cargoHome = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $env:USERPROFILE '.cargo' }
$env:CARGO_TARGET_DIR = if ($env:CARGO_TARGET_DIR) { "$env:CARGO_TARGET_DIR-dist" } else { Join-Path $root 'target\dist-build' }
$separator = [string][char]0x1f
$env:CARGO_ENCODED_RUSTFLAGS = @(
    '-C', 'target-feature=+crt-static',
    "--remap-path-prefix=$cargoHome=cargo",
    "--remap-path-prefix=$root=t2remote",
    "--remap-path-prefix=$env:CARGO_TARGET_DIR=target"
) -join $separator
cargo build --release --locked
if ($LASTEXITCODE -ne 0) { throw 'build failed' }

& "$PSScriptRoot\third-party.ps1"

$name = "T2Remote-v$version-windows-x64"
$stage = Join-Path $root "dist\$name"
if (Test-Path $stage) { Remove-Item $stage -Recurse -Force }
New-Item -ItemType Directory -Force "$stage\driver" | Out-Null
Copy-Item "$env:CARGO_TARGET_DIR\release\t2remote.exe" "$stage\T2Remote.exe"
Copy-Item README.md, README.en.md, LICENSE, THIRD_PARTY_LICENSES.txt, shortcuts.ps1 $stage
New-Item -ItemType Directory -Force "$stage\docs" | Out-Null
Copy-Item docs\tablet.jpg "$stage\docs"
Copy-Item driver\install-vdd.ps1, driver\uninstall-vdd.ps1, driver\install-gamepad.ps1 "$stage\driver"
Compress-Archive "$stage\*" "dist\$name.zip" -Force
"dist\$name.zip"
(Get-FileHash "dist\$name.zip" -Algorithm SHA256).Hash
