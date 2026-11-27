# Headless node package for Windows x64 (POOL40, agentic join):
#
#   powershell -ExecutionPolicy Bypass -File scripts\package-node-windows.ps1 [-Variant vulkan|cuda|cpu]
#
# Writes dist\node\hyverk-node-<version>-windows-x86_64-<variant>.tar.gz,
# flat like the other platforms: hyverk-node.exe and engines\ (llama.cpp,
# its DLLs, VERSION and SHA256SUMS). Built with tar.exe (Windows 10+), which
# install.ps1 and the node's self-update both read.
#
# Engines: the pinned llama.cpp release's Windows build for the variant
# (Vulkan runs on NVIDIA, AMD and Intel with a current driver; CUDA 12 for
# NVIDIA only; CPU as a last resort). Needs Rust (MSVC) and protoc, like
# scripts\package-windows.ps1. To sign, set TAURI_WINDOWS_SIGN_COMMAND as
# for that script: the node and every engine file are signed before pinning.
param([ValidateSet("vulkan", "cuda", "cpu")][string]$Variant = "vulkan")
$ErrorActionPreference = "Stop"

$LlamaBuild = if ($env:LLAMA_BUILD) { $env:LLAMA_BUILD } else { "b12606" }
$Triple = "x86_64-pc-windows-msvc"
$Root = Resolve-Path (Join-Path $PSScriptRoot "..")
$Cache = Join-Path $env:LOCALAPPDATA "hyverk\cache"
$Version = (Get-Content (Join-Path $Root "client\tray\src-tauri\tauri.conf.json") -Raw | ConvertFrom-Json).version
$Platform = "windows-x86_64-$Variant"
Write-Host "==> hyverk-node $Version for $Platform (llama.cpp $LlamaBuild)"

$env:HYVERK_VERSION = $Version
$env:HYVERK_PACKAGED = "1"
cargo build --release --locked -p hyverk-node --target $Triple --manifest-path (Join-Path $Root "Cargo.toml")
if ($LASTEXITCODE -ne 0) { throw "cargo build failed" }
$TargetDir = (cargo metadata --format-version 1 --no-deps --manifest-path (Join-Path $Root "Cargo.toml") | ConvertFrom-Json).target_directory
$NodeExe = Join-Path $TargetDir "$Triple\release\hyverk-node.exe"
if ((& $NodeExe version) -ne $Version) { throw "built node does not report $Version" }

$Asset = switch ($Variant) {
  "vulkan" { "win-vulkan-x64" }
  "cuda" { "win-cuda-12.4-x64" }
  "cpu" { "win-cpu-x64" }
}
New-Item -ItemType Directory -Force $Cache | Out-Null
$Zip = Join-Path $Cache "llama-$LlamaBuild-bin-$Asset.zip"
if (-not (Test-Path $Zip)) {
  $Url = "https://github.com/ggml-org/llama.cpp/releases/download/$LlamaBuild/llama-$LlamaBuild-bin-$Asset.zip"
  Invoke-WebRequest -Uri $Url -OutFile "$Zip.part" -UseBasicParsing
  Move-Item "$Zip.part" $Zip
}
$Unpacked = Join-Path $Cache "llama-$LlamaBuild-$Asset"
if (-not (Test-Path $Unpacked)) { Expand-Archive $Zip -DestinationPath $Unpacked }
$Bin = Split-Path (Get-ChildItem $Unpacked -Recurse -Filter llama-server.exe | Select-Object -First 1).FullName

$Stage = Join-Path ([System.IO.Path]::GetTempPath()) "hyverk-node-$([guid]::NewGuid())"
$Engines = Join-Path $Stage "engines"
New-Item -ItemType Directory -Force $Engines | Out-Null
Copy-Item $NodeExe (Join-Path $Stage "hyverk-node.exe")
# The engines, the libraries they link, and every ggml backend (loaded at
# run time). The other llama.cpp tools' *-impl.dll are left out.
Get-ChildItem $Bin -File | Where-Object {
  $_.Name -in @("llama-server.exe", "ggml-rpc-server.exe", "llama-server-impl.dll") -or
  ($_.Extension -eq ".dll" -and $_.Name -notlike "*-impl.dll") -or
  $_.Name -like "LICENSE*"
} | Copy-Item -Destination $Engines
if (-not (Test-Path (Join-Path $Engines "ggml-rpc-server.exe"))) {
  Copy-Item (Join-Path $Bin "rpc-server.exe") (Join-Path $Engines "ggml-rpc-server.exe")
}
Set-Content (Join-Path $Engines "VERSION") $LlamaBuild
# llama-server prints its version on stderr; under "Stop" Windows PowerShell 5
# turns any native stderr line into a terminating error, so relax it here.
$prev = $ErrorActionPreference; $ErrorActionPreference = "Continue"
& (Join-Path $Engines "llama-server.exe") --version 2>&1 | Out-Null
$ErrorActionPreference = $prev
if ($LASTEXITCODE -ne 0) { throw "packaged llama-server.exe does not start" }

if ($env:TAURI_WINDOWS_SIGN_COMMAND) {
  Write-Host "==> signing"
  Get-ChildItem $Stage -Recurse -File | Where-Object { $_.Extension -in ".exe", ".dll" } | ForEach-Object {
    $cmd = $env:TAURI_WINDOWS_SIGN_COMMAND.Replace("%1", "`"$($_.FullName)`"")
    cmd /c $cmd
    if ($LASTEXITCODE -ne 0) { throw "signing $($_.Name) failed" }
  }
}

# Pins after signing (POOL33): every engine file.
$Pins = Get-ChildItem $Engines -File | Where-Object { $_.Name -notin @("SHA256SUMS", "VERSION") -and $_.Name -notlike "LICENSE*" } | ForEach-Object {
  "$((Get-FileHash -Algorithm SHA256 $_.FullName).Hash.ToLower())  $($_.Name)"
}
[System.IO.File]::WriteAllLines((Join-Path $Engines "SHA256SUMS"), [string[]]$Pins)

$Out = Join-Path $Root "dist\node"
New-Item -ItemType Directory -Force $Out | Out-Null
$Tarball = Join-Path $Out "hyverk-node-$Version-$Platform.tar.gz"
tar.exe -C $Stage -czf $Tarball hyverk-node.exe engines
if ($LASTEXITCODE -ne 0) { throw "tar failed" }
Remove-Item $Stage -Recurse -Force
Write-Host ""
Write-Host "Package: $Tarball"
(Get-FileHash -Algorithm SHA256 $Tarball).Hash.ToLower()
