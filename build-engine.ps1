# Builds Madify-Engine.exe (100% pure-Rust Madify Engine) into dist\.  Usage: .\build-engine.ps1 [-Test] [-Check]
param([switch]$Test, [switch]$Check)
$ErrorActionPreference = 'Stop'
Set-Location $PSScriptRoot
$target = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { "$PSScriptRoot\target" }
function Invoke-Cargo { cargo @args; if ($LASTEXITCODE) { throw "cargo $args failed" } }

$cargoHome = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { "$HOME\.cargo" }
$env:RUSTFLAGS = "-C target-feature=+crt-static -C link-arg=/NODEFAULTLIB:libucrt.lib -C link-arg=/DEFAULTLIB:ucrt.lib --remap-path-prefix=$cargoHome=cargo --remap-path-prefix=$PSScriptRoot=madify"

if ($Check) {
    Invoke-Cargo check -p madify
    exit 0
}

New-Item -ItemType Directory -Force dist | Out-Null
if ($Test) { Invoke-Cargo test -p madify }
Invoke-Cargo build --release -p madify
Copy-Item "$target\release\madify.exe" dist\Madify-Engine.exe -Force
Get-Item dist\Madify-Engine.exe | ForEach-Object { '{0,-20} {1,8:N0} KB  {2}' -f $_.Name, ($_.Length / 1KB), (Get-FileHash $_ -Algorithm SHA256).Hash }
