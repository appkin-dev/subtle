# cargo with what Subtle's build needs on Windows: Visual Studio's environment (dev-env.ps1)
# and transcribe.cpp built once into app\target\transcribe (build-transcribe.ps1).
#   packaging\cargo.ps1 build --release
$ErrorActionPreference = "Stop"
. (Join-Path $PSScriptRoot "dev-env.ps1") | Out-Null
$prefix = Join-Path $PSScriptRoot "..\app\target\transcribe\install"
if (-not (Test-Path (Join-Path $prefix "lib\transcribe-link.json"))) { & (Join-Path $PSScriptRoot "build-transcribe.ps1") }
$env:TRANSCRIBE_DIR = (Resolve-Path $prefix).Path
Push-Location (Join-Path $PSScriptRoot "..\app")
try { cargo @args; exit $LASTEXITCODE } finally { Pop-Location }
