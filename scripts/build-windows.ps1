# Build Mira on Windows (PowerShell 5+ / PowerShell 7).
# Prerequisites: Rust (https://rustup.rs) + "Desktop development with C++" Visual Studio Build Tools.
$ErrorActionPreference = "Stop"
Set-Location (Split-Path -Parent $PSScriptRoot)
if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) {
    Write-Host "未找到 cargo。请先安装 Rust: https://rustup.rs" -ForegroundColor Red
    exit 1
}
cargo build --release
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
New-Item -ItemType Directory -Force dist | Out-Null
Copy-Item target\release\mira.exe dist\Mira.exe -Force
Compress-Archive -Force -Path dist\Mira.exe -DestinationPath dist\Mira-Windows-x64.zip
Write-Host "OK -> dist\Mira-Windows-x64.zip"
