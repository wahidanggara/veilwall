# Builds a release binary, optionally signs it, and writes a SHA-256 checksum.
#
#   powershell -ExecutionPolicy Bypass -File scripts\release.ps1
#
# Code signing is optional and needs a code-signing certificate you own:
#   $env:VEILWALL_SIGN_THUMBPRINT = "<certificate thumbprint in the CurrentUser\My store>"
#   $env:VEILWALL_TIMESTAMP_URL   = "http://timestamp.digicert.com"   # optional, this is the default
# Without a certificate the exe is left unsigned (Windows SmartScreen may warn on first run);
# the published SHA-256 lets users verify they got the exact file you built.
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root

cargo test --locked
if ($LASTEXITCODE -ne 0) { throw 'tests failed' }
cargo build --release --locked
if ($LASTEXITCODE -ne 0) { throw 'build failed' }

$dist = Join-Path $root 'dist'
New-Item -ItemType Directory -Force $dist | Out-Null
$exe = Join-Path $dist 'veilwall.exe'
Copy-Item (Join-Path $root 'target\release\veilwall.exe') $exe -Force

if ($env:VEILWALL_SIGN_THUMBPRINT) {
    $signtool = (Get-Command signtool.exe -ErrorAction SilentlyContinue).Source
    if (-not $signtool) {
        $signtool = Get-ChildItem "${env:ProgramFiles(x86)}\Windows Kits\10\bin\*\x64\signtool.exe" -ErrorAction SilentlyContinue |
            Sort-Object FullName -Descending | Select-Object -First 1 -ExpandProperty FullName
    }
    if (-not $signtool) { throw 'signtool.exe not found (install the Windows SDK)' }
    $ts = if ($env:VEILWALL_TIMESTAMP_URL) { $env:VEILWALL_TIMESTAMP_URL } else { 'http://timestamp.digicert.com' }
    & $signtool sign /sha1 $env:VEILWALL_SIGN_THUMBPRINT /fd SHA256 /tr $ts /td SHA256 $exe
    if ($LASTEXITCODE -ne 0) { throw 'signing failed' }
    & $signtool verify /pa $exe
    Write-Host 'Signed.'
} else {
    Write-Warning 'VEILWALL_SIGN_THUMBPRINT not set: the exe is NOT code-signed.'
}

$hash = (Get-FileHash $exe -Algorithm SHA256).Hash.ToLower()
"$hash *veilwall.exe" | Set-Content (Join-Path $dist 'veilwall.exe.sha256') -Encoding ascii
Write-Host "dist\veilwall.exe  SHA-256: $hash"