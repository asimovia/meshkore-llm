# Build the Hyverk installers for Windows x64: an NSIS setup .exe and an .msi.
#
#   powershell -ExecutionPolicy Bypass -File scripts\package-windows.ps1
#
# Needs Rust (MSVC toolchain), protoc, Node.js and, for the .msi, the WiX tools that
# Tauri downloads on first use. The engines are the Vulkan build of
# llama.cpp, which runs on NVIDIA, AMD and Intel GPUs with a current driver.
#
# Unsigned by default. To sign, set TAURI_WINDOWS_SIGN_COMMAND to a command
# that signs the file named by %1, for example
#   signtool sign /fd sha256 /tr http://timestamp.digicert.com /td sha256 /a %1
# The script signs the engines with it and hands it to Tauri, which signs
# the app, the node and both installers.
$ErrorActionPreference = "Stop"

$LlamaBuild = if ($env:LLAMA_BUILD) { $env:LLAMA_BUILD } else { "b12977" }
$Triple = "x86_64-pc-windows-msvc"
$Root = Resolve-Path (Join-Path $PSScriptRoot "..")
$Tray = Join-Path $Root "client\tray"
$SrcTauri = Join-Path $Tray "src-tauri"
$Cache = Join-Path $env:LOCALAPPDATA "hyverk\cache"

Write-Host "==> hyverk-node"
$env:HYVERK_PACKAGED = "1"
$env:HYVERK_VERSION = (Get-Content (Join-Path $SrcTauri "tauri.conf.json") -Raw | ConvertFrom-Json).version
cargo build --release --locked -p hyverk-node --target $Triple --manifest-path (Join-Path $Root "Cargo.toml")
if ($LASTEXITCODE -ne 0) { throw "cargo build failed" }
$TargetDir = (cargo metadata --format-version 1 --no-deps --manifest-path (Join-Path $Root "Cargo.toml") | ConvertFrom-Json).target_directory
New-Item -ItemType Directory -Force (Join-Path $SrcTauri "binaries") | Out-Null
Copy-Item (Join-Path $TargetDir "$Triple\release\hyverk-node.exe") (Join-Path $SrcTauri "binaries\hyverk-node-$Triple.exe") -Force

$BundledVersion = & (Join-Path $SrcTauri "binaries\hyverk-node-$Triple.exe") version
if ($LASTEXITCODE -ne 0 -or "$BundledVersion".Trim() -ne $env:HYVERK_VERSION) { throw "Bundled node version mismatch" }

Write-Host "==> llama.cpp $LlamaBuild (Vulkan)"
New-Item -ItemType Directory -Force $Cache | Out-Null
$Zip = Join-Path $Cache "llama-$LlamaBuild-bin-win-vulkan-x64.zip"
if (-not (Test-Path $Zip)) {
  $Url = "https://github.com/ggml-org/llama.cpp/releases/download/$LlamaBuild/llama-$LlamaBuild-bin-win-vulkan-x64.zip"
  Invoke-WebRequest -Uri $Url -OutFile "$Zip.part" -UseBasicParsing
  Move-Item "$Zip.part" $Zip
}
$Unpacked = Join-Path $Cache "llama-$LlamaBuild-win-vulkan"
if (-not (Test-Path $Unpacked)) { Expand-Archive $Zip -DestinationPath $Unpacked }
$Bin = Split-Path (Get-ChildItem $Unpacked -Recurse -Filter llama-server.exe | Select-Object -First 1).FullName

# The engines, the libraries they link, and every ggml backend: the CPU and
# Vulkan backends are loaded at run time, so a dependency walk misses them.
# The *-impl.dll files of the other llama.cpp tools are left out.
$Engines = Join-Path $SrcTauri "engines"
if (Test-Path $Engines) { Remove-Item $Engines -Recurse -Force }
New-Item -ItemType Directory $Engines | Out-Null
Get-ChildItem $Bin -File | Where-Object {
  $_.Name -in @("llama-server.exe", "ggml-rpc-server.exe", "llama-server-impl.dll") -or
  ($_.Extension -eq ".dll" -and $_.Name -notlike "*-impl.dll") -or
  $_.Name -like "LICENSE*"
} | Copy-Item -Destination $Engines
Set-Content (Join-Path $Engines "VERSION") $LlamaBuild
# llama-server prints its version on stderr; under "Stop" Windows PowerShell 5
# turns any native stderr line into a terminating error, so relax it here.
$prev = $ErrorActionPreference; $ErrorActionPreference = "Continue"
& (Join-Path $Engines "llama-server.exe") --version 2>&1 | Out-Null
$ErrorActionPreference = $prev
if ($LASTEXITCODE -ne 0) { throw "bundled llama-server.exe does not start" }

if ($env:TAURI_WINDOWS_SIGN_COMMAND) {
  Write-Host "==> signing engines"
  Get-ChildItem $Engines -File | Where-Object { $_.Extension -in ".exe", ".dll" } | ForEach-Object {
    $cmd = $env:TAURI_WINDOWS_SIGN_COMMAND.Replace("%1", "`"$($_.FullName)`"")
    cmd /c $cmd
    if ($LASTEXITCODE -ne 0) { throw "signing $($_.Name) failed" }
  }
}

# Pins of the engines as shipped (signed): a packaged node runs them only
# when they match, and never an engine found on PATH (POOL33).
$Pins = foreach ($n in @("llama-server.exe", "ggml-rpc-server.exe")) {
  "$((Get-FileHash -Algorithm SHA256 (Join-Path $Engines $n)).Hash.ToLower())  $n"
}
Set-Content (Join-Path $Engines "SHA256SUMS") $Pins

Write-Host "==> installers"
Push-Location $Tray
try {
  npm ci --no-audit --no-fund
  $BuildArgs = @("tauri", "build", "--target", $Triple, "--bundles", "nsis,msi")
  $Bundle = @{}
  if ($env:TAURI_WINDOWS_SIGN_COMMAND) { $Bundle.windows = @{ signCommand = $env:TAURI_WINDOWS_SIGN_COMMAND } }
  # Without the updater's private key (CI, store builds) the build makes no
  # updater artifacts instead of failing: the Store updates its own builds.
  if (-not $env:TAURI_SIGNING_PRIVATE_KEY) { $Bundle.createUpdaterArtifacts = $false }
  if ($Bundle.Count -gt 0) {
    $Override = @{ bundle = $Bundle } | ConvertTo-Json -Compress -Depth 4
    $OverrideFile = Join-Path $env:TEMP "hyverk-build.json"
    Set-Content $OverrideFile $Override
    $BuildArgs += @("--config", $OverrideFile)
  }
  npx @BuildArgs
  if ($LASTEXITCODE -ne 0) { throw "tauri build failed" }
} finally { Pop-Location }

$TrayTarget = (cargo metadata --format-version 1 --no-deps --manifest-path (Join-Path $SrcTauri "Cargo.toml") | ConvertFrom-Json).target_directory
$Bundle = Join-Path $TrayTarget "$Triple\release\bundle"
$Dist = Join-Path $Root "dist"
New-Item -ItemType Directory -Force $Dist | Out-Null
Get-ChildItem (Join-Path $Bundle "nsis\*.exe"), (Join-Path $Bundle "msi\*.msi") | Copy-Item -Destination $Dist
Get-ChildItem $Dist
