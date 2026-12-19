# Builds gymia-render and copies it to binaries/ under the name Tauri expects
# for a sidecar: gymia-render-<target triple>.exe
$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
Push-Location $root
try {
  cargo build --release
  if ($LASTEXITCODE -ne 0) { throw "cargo build failed" }
} finally { Pop-Location }
$triple = (rustc -vV | Select-String '^host: (.+)$').Matches[0].Groups[1].Value
New-Item -ItemType Directory -Force (Join-Path $PSScriptRoot "binaries") | Out-Null
Copy-Item (Join-Path $root "target\release\gymia-render.exe") (Join-Path $PSScriptRoot "binaries\gymia-render-$triple.exe") -Force
Write-Host "sidecar: binaries\gymia-render-$triple.exe"
