# Builds "TV Control.exe" from the Rust source and puts it next to the scrcpy folder.
# Needs Rust (rustup). Works offline once the crates have been downloaded one time.
$ErrorActionPreference = 'Stop'
$crate = Join-Path $PSScriptRoot 'pc-app'
Get-Process 'TV Control' -ErrorAction SilentlyContinue | Where-Object { $_.Path -like "$(Split-Path $PSScriptRoot)*" } | Stop-Process -Force
# keep your own folder names (user name, project path) out of the exe
$cargoHome = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $env:USERPROFILE '.cargo' }
$env:CARGO_ENCODED_RUSTFLAGS = @("--remap-path-prefix=$cargoHome=cargo", "--remap-path-prefix=$crate=tv-control", "--remap-path-prefix=$env:USERPROFILE=home") -join [char]0x1f
Push-Location $crate
try {
    cargo build --release --offline
    if ($LASTEXITCODE) { cargo build --release }
    if ($LASTEXITCODE) { throw 'cargo build failed' }
} finally { Pop-Location }
Copy-Item "$crate\target\release\tv-control.exe" (Join-Path (Split-Path $PSScriptRoot) 'TV Control.exe') -Force
Write-Host 'Built: TV Control.exe'
