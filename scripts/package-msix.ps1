# Build the Microsoft Store package (MSIX, x64) of the store build (POOL50/51).
#
#   powershell -ExecutionPolicy Bypass -File scripts\package-msix.ps1
#
# Run scripts\package-windows.ps1 first (node, engines). Identity comes from
# Partner Center (Product identity page) through these variables:
#   MSIX_IDENTITY_NAME, MSIX_PUBLISHER (CN=...), MSIX_PUBLISHER_NAME
# Without them a local test identity is used. The Store signs the uploaded
# package; for a local install, sign it with a test certificate whose
# subject equals MSIX_PUBLISHER (MSIX_TEST_PFX, MSIX_TEST_PFX_PASSWORD).
$ErrorActionPreference = "Stop"
$Triple = "x86_64-pc-windows-msvc"
$Root = Resolve-Path (Join-Path $PSScriptRoot "..")
$Tray = Join-Path $Root "client\tray"
$SrcTauri = Join-Path $Tray "src-tauri"

$Name = if ($env:MSIX_IDENTITY_NAME) { $env:MSIX_IDENTITY_NAME } else { "MeshKore.LLM.Test" }
$Publisher = if ($env:MSIX_PUBLISHER) { $env:MSIX_PUBLISHER } else { "CN=MeshKore Test" }
$PublisherName = if ($env:MSIX_PUBLISHER_NAME) { $env:MSIX_PUBLISHER_NAME } else { "MeshKore" }
$Semver = (Get-Content (Join-Path $SrcTauri "tauri.conf.json") | ConvertFrom-Json).version
$Version = "$Semver.0"

Write-Host "==> store build of the app"
Push-Location $Tray
try {
  npm ci --no-audit --no-fund
  $Override = @{ bundle = @{ createUpdaterArtifacts = $false } } | ConvertTo-Json -Compress -Depth 4
  $OverrideFile = Join-Path $env:TEMP "hyverk-store.json"
  Set-Content $OverrideFile $Override
  npx tauri build --target $Triple --features store --no-bundle --config $OverrideFile
  if ($LASTEXITCODE -ne 0) { throw "tauri build (store) failed" }
} finally { Pop-Location }

$TrayTarget = (cargo metadata --format-version 1 --no-deps --manifest-path (Join-Path $SrcTauri "Cargo.toml") | ConvertFrom-Json).target_directory
$Release = Join-Path $TrayTarget "$Triple\release"
$Stage = Join-Path $Root "dist\msix-stage"
if (Test-Path $Stage) { Remove-Item $Stage -Recurse -Force }
New-Item -ItemType Directory -Force (Join-Path $Stage "Assets") | Out-Null
Copy-Item (Join-Path $Release "hyverk.exe") $Stage
# The sidecar sits next to the app without its target triple, as Tauri's
# own installers place it.
Copy-Item (Join-Path $SrcTauri "binaries\hyverk-node-$Triple.exe") (Join-Path $Stage "hyverk-node.exe")
Copy-Item (Join-Path $SrcTauri "engines") (Join-Path $Stage "engines") -Recurse
foreach ($i in @("StoreLogo.png", "Square150x150Logo.png", "Square44x44Logo.png")) {
  Copy-Item (Join-Path $SrcTauri "icons\$i") (Join-Path $Stage "Assets\$i")
}
$Manifest = Get-Content (Join-Path $Root "packaging\msix\AppxManifest.xml.in") -Raw
$Manifest = $Manifest.Replace("@IDENTITY_NAME@", $Name).Replace("@PUBLISHER@", $Publisher).Replace("@PUBLISHER_NAME@", $PublisherName).Replace("@VERSION@", $Version)
Set-Content (Join-Path $Stage "AppxManifest.xml") $Manifest -Encoding UTF8

$Sdk = Get-ChildItem "${env:ProgramFiles(x86)}\Windows Kits\10\bin" -Directory | Where-Object { $_.Name -like "10.*" } | Sort-Object Name -Descending | Select-Object -First 1
$MakeAppx = Join-Path $Sdk.FullName "x64\makeappx.exe"
$Out = Join-Path $Root "dist\MeshKore-LLM_${Semver}_x64.msix"
& $MakeAppx pack /o /d $Stage /p $Out
if ($LASTEXITCODE -ne 0) { throw "makeappx failed" }
if ($env:MSIX_TEST_PFX) {
  & (Join-Path $Sdk.FullName "x64\signtool.exe") sign /fd SHA256 /f $env:MSIX_TEST_PFX /p $env:MSIX_TEST_PFX_PASSWORD $Out
  if ($LASTEXITCODE -ne 0) { throw "signtool failed" }
}
Get-Item $Out
