# MeshKore LLM pool: install, update or remove a node on Windows (x64).
#
#   irm https://llm.meshkore.com/install.ps1 | iex
#   & ([scriptblock]::Create((irm https://llm.meshkore.com/install.ps1))) -NoLend
#   & ([scriptblock]::Create((irm https://llm.meshkore.com/install.ps1))) -Uninstall
#   $env:MESHKORE_WALLET='mkw_...'; irm https://llm.meshkore.com/install.ps1 | iex
#     (earn into the wallet made at https://llm.meshkore.com/contribute)
#
# What it does, in order:
#   1. Detects the GPU (NVIDIA: CUDA, else Vulkan, else CPU).
#   2. Downloads the release manifest from data.meshkore.com and checks its
#      Ed25519 signature against the release key below (also published at
#      https://llm.meshkore.com/join). Nothing is installed if it does not
#      verify. The verifier first proves itself on the RFC 8032 test vector.
#   3. Downloads this machine's build from data.meshkore.com only, checks its
#      size and SHA-256 against the signed manifest, then every engine file
#      against the pins packaged with it.
#   4. Installs under %LOCALAPPDATA%\MeshKore\node without any window or
#      prompt (no administrator rights), starts the node, keeps it running at
#      logon (a Scheduled Task), and switches lending on.
# Re-running it updates; it is safe to run any number of times.
param(
  [switch]$NoLend,
  [ValidateRange(0.1, 0.9)][double]$Share = 0,
  [string]$Name = "",
  [string]$Wallet = $env:MESHKORE_WALLET,
  [switch]$Uninstall,
  [switch]$Purge,
  [switch]$SelfTest
)
$ErrorActionPreference = "Stop"
if ($Wallet -and $Wallet -cnotmatch '^mkw_[0-9a-f]{64}$') { throw "error: -Wallet takes mkw_ and 64 lowercase hex characters" }
Add-Type -AssemblyName System.Numerics
$ProgressPreference = "SilentlyContinue"
[Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12

$ReleaseKey = "@RELEASE_KEY@"
$Mirror = "https://data.meshkore.com/downloads/node"
$Api = "http://127.0.0.1:17080"
$TaskName = "MeshKore LLM node"
$State = if ($env:HYVERK_STATE_DIR) { $env:HYVERK_STATE_DIR } else { Join-Path $env:USERPROFILE ".hyverk" }
$Root = if ($env:HYVERK_INSTALL_ROOT) { $env:HYVERK_INSTALL_ROOT } else { Join-Path $env:LOCALAPPDATA "MeshKore\node" }

function Say($m) { Write-Host "==> $m" }
function Fail($m) { throw "error: $m" }

# --- Ed25519 (RFC 8032) verification with .NET BigInteger -------------------
# PowerShell names are case-insensitive: every name below is distinct.
$script:Pm = [System.Numerics.BigInteger]::Pow(2, 255) - 19
$script:Lo = [System.Numerics.BigInteger]::Pow(2, 252) + [System.Numerics.BigInteger]::Parse("27742317777372353535851937790883648493")
function BMod([System.Numerics.BigInteger]$x) {
  $r = [System.Numerics.BigInteger]::Remainder($x, $script:Pm)
  if ($r.Sign -lt 0) { $r = [System.Numerics.BigInteger]::Add($r, $script:Pm) }
  return $r
}
function BMul($x, $y) { BMod ([System.Numerics.BigInteger]::Multiply($x, $y)) }
function BAdd($x, $y) { BMod ([System.Numerics.BigInteger]::Add($x, $y)) }
function BSub($x, $y) { BMod ([System.Numerics.BigInteger]::Subtract($x, $y)) }
function BInv($x) { [System.Numerics.BigInteger]::ModPow((BMod $x), [System.Numerics.BigInteger]::Subtract($script:Pm, 2), $script:Pm) }
$script:Dc = BMul (BMod ([System.Numerics.BigInteger]::new(-121665))) (BInv ([System.Numerics.BigInteger]::new(121666)))
$script:Sm1 = [System.Numerics.BigInteger]::ModPow(2, [System.Numerics.BigInteger]::Divide([System.Numerics.BigInteger]::Subtract($script:Pm, 1), 4), $script:Pm)

function PtAdd($pa, $pb) {
  $ta = BMul (BSub $pa[1] $pa[0]) (BSub $pb[1] $pb[0])
  $tb = BMul (BAdd $pa[1] $pa[0]) (BAdd $pb[1] $pb[0])
  $tc = BMul (BMul (BMul 2 $pa[3]) $pb[3]) $script:Dc
  $td = BMul (BMul 2 $pa[2]) $pb[2]
  $te = BSub $tb $ta; $tf = BSub $td $tc; $tg = BAdd $td $tc; $th = BAdd $tb $ta
  return , @((BMul $te $tf), (BMul $tg $th), (BMul $tf $tg), (BMul $te $th))
}
function PtMul([System.Numerics.BigInteger]$scalar, $pt) {
  $acc = @([System.Numerics.BigInteger]::Zero, [System.Numerics.BigInteger]::One, [System.Numerics.BigInteger]::One, [System.Numerics.BigInteger]::Zero)
  while ($scalar.Sign -gt 0) {
    if (-not $scalar.IsEven) { $acc = PtAdd $acc $pt }
    $pt = PtAdd $pt $pt
    $scalar = [System.Numerics.BigInteger]::Divide($scalar, 2)
  }
  return , $acc
}
function PtEqual($pa, $pb) {
  (BSub (BMul $pa[0] $pb[2]) (BMul $pb[0] $pa[2])).IsZero -and (BSub (BMul $pa[1] $pb[2]) (BMul $pb[1] $pa[2])).IsZero
}
function RecoverX([System.Numerics.BigInteger]$yv, [bool]$neg) {
  if ($yv -ge $script:Pm) { return $null }
  $x2 = BMul (BSub (BMul $yv $yv) 1) (BInv (BAdd (BMul (BMul $script:Dc $yv) $yv) 1))
  if ($x2.IsZero) { if ($neg) { return $null } else { return [System.Numerics.BigInteger]::Zero } }
  $xv = [System.Numerics.BigInteger]::ModPow($x2, [System.Numerics.BigInteger]::Divide([System.Numerics.BigInteger]::Add($script:Pm, 3), 8), $script:Pm)
  if (-not (BSub (BMul $xv $xv) $x2).IsZero) { $xv = BMul $xv $script:Sm1 }
  if (-not (BSub (BMul $xv $xv) $x2).IsZero) { return $null }
  if ((-not $xv.IsEven) -ne $neg) { $xv = [System.Numerics.BigInteger]::Subtract($script:Pm, $xv) }
  return $xv
}
function LeInt([byte[]]$bytes) { [System.Numerics.BigInteger]::new([byte[]]($bytes + [byte[]]@(0))) }
function Decompress([byte[]]$enc) {
  if ($enc.Length -ne 32) { return $null }
  $copy = [byte[]]$enc.Clone()
  $neg = ($copy[31] -band 0x80) -ne 0
  $copy[31] = $copy[31] -band 0x7f
  $yv = LeInt $copy
  $xv = RecoverX $yv $neg
  if ($null -eq $xv) { return $null }
  return , @($xv, $yv, [System.Numerics.BigInteger]::One, (BMul $xv $yv))
}
function FromHex([string]$hex) {
  if ($hex.Length % 2 -ne 0 -or $hex -notmatch '^[0-9a-fA-F]*$') { return $null }
  $out = New-Object byte[] ($hex.Length / 2)
  for ($i = 0; $i -lt $out.Length; $i++) { $out[$i] = [Convert]::ToByte($hex.Substring(2 * $i, 2), 16) }
  return , $out
}
$script:Gy = BMul 4 (BInv 5)
$script:Gx = RecoverX $script:Gy $false
$script:Base = @($script:Gx, $script:Gy, [System.Numerics.BigInteger]::One, (BMul $script:Gx $script:Gy))

function Test-Ed25519([string]$KeyHex, [string]$SigHex, [byte[]]$Msg) {
  $pub = FromHex $KeyHex; $sig = FromHex $SigHex
  if ($null -eq $pub -or $null -eq $sig -or $pub.Length -ne 32 -or $sig.Length -ne 64) { return $false }
  $pa = Decompress $pub
  $rEnc = [byte[]]$sig[0..31]
  $pr = Decompress $rEnc
  if ($null -eq $pa -or $null -eq $pr) { return $false }
  $sv = LeInt ([byte[]]$sig[32..63])
  if ($sv -ge $script:Lo) { return $false }
  $sha = [System.Security.Cryptography.SHA512]::Create()
  $h = LeInt ($sha.ComputeHash([byte[]]($rEnc + $pub + $Msg)))
  $h = [System.Numerics.BigInteger]::Remainder($h, $script:Lo)
  return (PtEqual (PtMul $sv $script:Base) (PtAdd $pr (PtMul $h $pa)))
}

# The verifier proves itself before it is trusted: RFC 8032, test 2, must
# pass, and the same signature over another message must not.
function Assert-Verifier {
  $k = "3d4017c3e843895a92b70aa74d1b7ebc9c982ccf2ec4968cc0cd55f12af4660c"
  $s = "92a009a9f0d4cab8720e820b5f642540a2b27b5416503f8fb3762223ebdb69da085ac1e43e15996e458f3613d0f11d8c387b2eaeb4302aeeb00d291612bb0c00"
  if (-not (Test-Ed25519 $k $s ([byte[]]@(0x72)))) { Fail "the Ed25519 verifier fails the RFC 8032 vector on this machine" }
  if (Test-Ed25519 $k $s ([byte[]]@(0x73))) { Fail "the Ed25519 verifier accepts a forged signature on this machine" }
}
if ($SelfTest) { Assert-Verifier; Write-Host "Ed25519 verifier: ok"; return }

# --- helpers ----------------------------------------------------------------
if ($env:HYVERK_INSTALL_TEST_KEY -or $env:HYVERK_INSTALL_TEST_MIRROR) {
  Write-Warning "TEST MODE: release key or mirror overridden by the environment"
  if ($env:HYVERK_INSTALL_TEST_KEY) { $ReleaseKey = $env:HYVERK_INSTALL_TEST_KEY }
  if ($env:HYVERK_INSTALL_TEST_MIRROR) { $Mirror = $env:HYVERK_INSTALL_TEST_MIRROR }
}
function Fetch($url, $dest) {
  if (-not $url.StartsWith("https://") -and -not $env:HYVERK_INSTALL_TEST_MIRROR) { Fail "refusing non-https URL $url" }
  Invoke-WebRequest -Uri $url -OutFile $dest -UseBasicParsing
}
function Sha256($path) { (Get-FileHash -Algorithm SHA256 $path).Hash.ToLower() }
function Test-Pins($dir) {
  $pins = Join-Path $dir "engines\SHA256SUMS"
  if (-not (Test-Path $pins)) { Fail "package has no engines\SHA256SUMS" }
  $n = 0
  foreach ($line in Get-Content $pins) {
    if (-not $line.Trim()) { continue }
    $want, $file = $line -split '\s+', 2
    $file = $file.Trim().TrimStart('*')
    if ($file -match '[\\/]|\.\.') { Fail "bad name in SHA256SUMS: $file" }
    if ((Sha256 (Join-Path $dir "engines\$file")) -ne $want.ToLower()) { Fail "engine file $file does not match its pin" }
    $n++
  }
  if ($n -eq 0) { Fail "SHA256SUMS pins nothing" }
}
function Api-Up { try { Invoke-RestMethod "$Api/status" -TimeoutSec 3 | Out-Null; $true } catch { $false } }
function Stop-Node {
  Stop-ScheduledTask -TaskName $TaskName -ErrorAction SilentlyContinue
  # The launcher and the node it runs; the node's job object takes the engines.
  Get-CimInstance Win32_Process -ErrorAction SilentlyContinue |
    Where-Object { $_.CommandLine -and $_.CommandLine -like "*$Root*" -and $_.ProcessId -ne $PID } |
    ForEach-Object { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }
}

# --- uninstall --------------------------------------------------------------
if ($Uninstall) {
  Say "Stopping the node"
  Stop-Node
  Unregister-ScheduledTask -TaskName $TaskName -Confirm:$false -ErrorAction SilentlyContinue
  if (Test-Path $Root) { Remove-Item $Root -Recurse -Force }
  if ($Purge) { Say "Deleting $State (identity key, settings, models)"; Remove-Item $State -Recurse -Force -ErrorAction SilentlyContinue }
  else { Say "Kept $State (identity key, settings, models); -Purge deletes it" }
  Say "Uninstalled"
  return
}

if (-not [Environment]::Is64BitOperatingSystem -or $env:PROCESSOR_ARCHITECTURE -ne "AMD64") { Fail "Windows x64 only" }
if (-not (Get-Command tar.exe -ErrorAction SilentlyContinue)) { Fail "tar.exe is missing (Windows 10 1803 or later has it)" }
if ((Api-Up) -and -not (Test-Path (Join-Path $Root "install.json"))) {
  Fail "a node already answers on $Api (the desktop app?). Quit it or uninstall it first: one node per machine."
}

$Accel = "cpu"
if ((Get-Command nvidia-smi -ErrorAction SilentlyContinue) -and (& nvidia-smi -L 2>$null)) { $Accel = "cuda" }
elseif (Test-Path (Join-Path $env:WINDIR "System32\vulkan-1.dll")) { $Accel = "vulkan" }

# --- manifest ---------------------------------------------------------------
if ($ReleaseKey -notmatch "^[0-9a-f]{64}$") { Fail "this installer has no release key; download it from https://llm.meshkore.com/install.ps1" }
Assert-Verifier
$Tmp = Join-Path ([IO.Path]::GetTempPath()) "hyverk-install-$([guid]::NewGuid())"
New-Item -ItemType Directory $Tmp | Out-Null
try {
  Say "Checking the release manifest"
  Fetch "$Mirror/manifest.json" (Join-Path $Tmp "manifest.json")
  Fetch "$Mirror/manifest.json.sig" (Join-Path $Tmp "manifest.json.sig")
  $body = [IO.File]::ReadAllBytes((Join-Path $Tmp "manifest.json"))
  $sig = (Get-Content (Join-Path $Tmp "manifest.json.sig") -Raw).Trim()
  if (-not (Test-Ed25519 $ReleaseKey $sig $body)) { Fail "the release manifest's signature does not verify: refusing to install" }
  $Manifest = [Text.Encoding]::UTF8.GetString($body) | ConvertFrom-Json
  $Version = $Manifest.version
  # Never go back to an older release (POOL70): an old manifest is still
  # validly signed. HYVERK_ALLOW_DOWNGRADE=1 does it on purpose.
  $installedFile = Join-Path $Root "current"
  if ((Test-Path $installedFile) -and $env:HYVERK_ALLOW_DOWNGRADE -ne "1") {
    $installed = (Get-Content $installedFile -Raw).Trim()
    $a = $null; $b = $null
    if ([version]::TryParse($Version, [ref]$a) -and [version]::TryParse($installed, [ref]$b) -and $a -lt $b) {
      Fail "the manifest offers $Version, older than the installed $installed: refusing a downgrade (set HYVERK_ALLOW_DOWNGRADE=1 to do it on purpose)"
    }
  }
  $order = switch ($Accel) { "cuda" { "cuda", "vulkan", "cpu" } "vulkan" { "vulkan", "cpu" } default { "cpu" } }
  $Platform = $null
  foreach ($a in $order) { if ($Manifest.artifacts."windows-x86_64-$a") { $Platform = "windows-x86_64-$a"; break } }
  if (-not $Platform) { Fail "the manifest has no build for windows-x86_64 ($Accel)" }
  Say "hyverk-node $Version for $Platform"
  if ($Accel -eq "cpu") { Write-Warning "no GPU found: the node can use the pool but has nothing to lend" }

  New-Item -ItemType Directory -Force (Join-Path $Root "versions"), (Join-Path $Root "logs") | Out-Null
  $Dest = Join-Path $Root "versions\$Version"
  $have = $false
  if (Test-Path (Join-Path $Dest "hyverk-node.exe")) { try { Test-Pins $Dest; $have = $true } catch { $have = $false } }
  if ($have) {
    Say "Version $Version is already in place"
  } else {
    $art = $Manifest.artifacts.$Platform
    if (-not $art.url.StartsWith("https://data.meshkore.com/downloads/node/")) { Fail "manifest points outside data.meshkore.com: $($art.url)" }
    $url = $art.url
    if ($env:HYVERK_INSTALL_TEST_MIRROR) { $url = "$Mirror/" + $url.Substring("https://data.meshkore.com/downloads/node/".Length) }
    $pkg = Join-Path $Tmp "node.tar.gz"
    Say "Downloading $(Split-Path $url -Leaf)"
    Fetch $url $pkg
    if ((Get-Item $pkg).Length -ne [int64]$art.bytes) { Fail "package size does not match the signed manifest" }
    if ((Sha256 $pkg) -ne $art.sha256) { Fail "package SHA-256 does not match the signed manifest" }
    $stage = Join-Path $Root "versions\.stage-$Version"
    if (Test-Path $stage) { Remove-Item $stage -Recurse -Force }
    New-Item -ItemType Directory $stage | Out-Null
    tar.exe -xzf $pkg -C $stage
    if ($LASTEXITCODE -ne 0) { Fail "cannot unpack the package" }
    if (-not (Test-Path (Join-Path $stage "hyverk-node.exe"))) { Fail "the package has no hyverk-node.exe" }
    Test-Pins $stage
    $authenticode = Get-AuthenticodeSignature (Join-Path $stage "hyverk-node.exe")
    if ($authenticode.Status -eq "HashMismatch") { Fail "hyverk-node.exe's signature is broken" }
    Stop-Node
    if (Test-Path $Dest) { Remove-Item $Dest -Recurse -Force }
    Move-Item $stage $Dest
  }
} finally {
  Remove-Item $Tmp -Recurse -Force -ErrorAction SilentlyContinue
}

Set-Content (Join-Path $Root "install.json") "{`"platform`":`"$Platform`"}" -Encoding ASCII
Set-Content (Join-Path $Root "current.tmp") $Version -Encoding ASCII
Move-Item (Join-Path $Root "current.tmp") (Join-Path $Root "current") -Force
Remove-Item (Join-Path $Root "tries") -ErrorAction SilentlyContinue
$good = if (Test-Path (Join-Path $Root "good")) { (Get-Content (Join-Path $Root "good")).Trim() } else { "" }
Get-ChildItem (Join-Path $Root "versions") -Directory | Where-Object { $_.Name -notin @($Version, $good) } |
  Remove-Item -Recurse -Force -ErrorAction SilentlyContinue

# The launcher: runs ./current, restarts the node when it exits (an update
# exits on purpose), and after three failed starts of a new version goes
# back to the last one that reached the hub (./good).
$nameArg = if ($Name) { "'--name', '$($Name.Replace("'", "''"))'" } else { "" }
@"
# Written by install.ps1 (https://llm.meshkore.com/install.ps1); rewritten on each install.
`$Root = '$($Root.Replace("'", "''"))'
Set-Location `$Root
while (`$true) {
  `$v = (Get-Content (Join-Path `$Root 'current')).Trim()
  `$g = if (Test-Path (Join-Path `$Root 'good')) { (Get-Content (Join-Path `$Root 'good')).Trim() } else { `$v }
  if (`$v -ne `$g -and (Test-Path (Join-Path `$Root "versions\`$g\hyverk-node.exe"))) {
    `$n = 1 + [int]((Get-Content (Join-Path `$Root 'tries') -ErrorAction SilentlyContinue) | Select-Object -First 1)
    Set-Content (Join-Path `$Root 'tries') `$n
    if (`$n -gt 3) { Set-Content (Join-Path `$Root 'current') `$g; Remove-Item (Join-Path `$Root 'tries'); `$v = `$g }
  }
  `$log = Join-Path `$Root 'logs\node.log'
  if ((Test-Path `$log) -and (Get-Item `$log).Length -gt 20MB) { Move-Item `$log "`$log.1" -Force }
  & (Join-Path `$Root "versions\`$v\hyverk-node.exe") pool $nameArg *>> `$log
  Start-Sleep -Seconds 5
}
"@ | Set-Content (Join-Path $Root "run.ps1") -Encoding UTF8

# A stable path for agents: hyverk-node.cmd ctl status
"@echo off`r`nset /p V=<`"%~dp0current`"`r`n`"%~dp0versions\%V%\hyverk-node.exe`" %*`r`n" | Set-Content (Join-Path $Root "hyverk-node.cmd") -Encoding ASCII -NoNewline

Say "Starting at logon and now"
Stop-Node
$ps = Join-Path $env:WINDIR "System32\WindowsPowerShell\v1.0\powershell.exe"
$action = New-ScheduledTaskAction -Execute $ps -Argument "-NoProfile -NonInteractive -WindowStyle Hidden -ExecutionPolicy Bypass -File `"$(Join-Path $Root 'run.ps1')`""
$trigger = New-ScheduledTaskTrigger -AtLogOn -User "$env:USERDOMAIN\$env:USERNAME"
$settings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -ExecutionTimeLimit ([TimeSpan]::Zero) -RestartCount 999 -RestartInterval (New-TimeSpan -Minutes 1) -MultipleInstances IgnoreNew
$principal = New-ScheduledTaskPrincipal -UserId "$env:USERDOMAIN\$env:USERNAME" -LogonType Interactive -RunLevel Limited
Register-ScheduledTask -TaskName $TaskName -Action $action -Trigger $trigger -Settings $settings -Principal $principal -Force | Out-Null
Start-ScheduledTask -TaskName $TaskName

$up = $false
for ($i = 0; $i -lt 30; $i++) { if (Api-Up) { $up = $true; break }; Start-Sleep 2 }
if (-not $up) { Write-Warning "the node did not answer on $Api within a minute; see $(Join-Path $Root 'logs\node.log')"; return }
$change = @{ lending = -not $NoLend }
if ($Share -gt 0) { $change.memory_fraction = $Share }
try { Invoke-RestMethod "$Api/control/settings" -Method Post -ContentType "application/json" -Body ($change | ConvertTo-Json) | Out-Null }
catch { Write-Warning "could not set lending; run: hyverk-node ctl lend on" }
if ($Wallet) {
  # Earn into the wallet the person made on the site (POOL77).
  try {
    Invoke-RestMethod "$Api/control/wallet" -Method Post -ContentType "application/json" -Body (@{ wallet = $Wallet } | ConvertTo-Json) | Out-Null
    $nick = try { (Invoke-RestMethod "https://llm.meshkore.com/pool/v1/profile/$Wallet" -TimeoutSec 5).nickname } catch { $null }
    if ($nick) { Say "Earning into $Wallet (profile: $nick)" } else { Say "Earning into $Wallet" }
  } catch { Write-Warning "could not set the wallet; run: hyverk-node ctl wallet $Wallet" }
}
Say "Waiting for the node to reach the hub"
for ($i = 0; $i -lt 40; $i++) {
  $s = try { Invoke-RestMethod "$Api/status" -TimeoutSec 3 } catch { $null }
  if ($s -and $s.engine.connected) { break }
  Start-Sleep 3
}
if ($s) { Write-Host ("version {0}  lending {1}  connected {2}  role {3}" -f $s.version, $s.lending, $s.engine.connected, $s.engine.role) }
Say "Done. Status: irm $Api/status   (lending, engine.role, engine.state)"
