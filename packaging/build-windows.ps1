# Subtle for Windows, built here, natively: one program, Subtle.exe, with the speech engine
# (transcribe.cpp) and SQLite in it and its page inside. It needs Visual Studio (or its
# Build Tools) with "Desktop development with C++" and its "C++ CMake tools", and Rust.
#
#   packaging\build-windows.ps1              build\installers\Subtle_VERSION_x64.exe: the program
#                                            alone, to run from anywhere (it needs WebView2,
#                                            which Windows 10 and 11 have)
#   packaging\build-windows.ps1 -Installer   also build\installers\Subtle_VERSION_x64-setup.exe:
#                                            installs for the user, with the licences in legal\,
#                                            and updates itself (tauri-cli and cargo-about are
#                                            installed if missing; legal.sh runs in Git's bash)
#   -Vulkan                                  speech recognition on the graphics card too (Vulkan SDK)
param([switch]$Installer, [switch]$Vulkan)
$ErrorActionPreference = "Stop"
. (Join-Path $PSScriptRoot "dev-env.ps1") | Out-Null
$root = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path
$version = (Get-Content (Join-Path $root "app\tauri.conf.json") -Raw | ConvertFrom-Json).version
$prefix = Join-Path $root "app\target\transcribe\install"
$built = Join-Path $prefix "subtle-build.txt"
# For any x64 processor with AVX2, the GPU too with -Vulkan; built again when that changes.
$wanted = "cpu=avx2 vulkan=$([int][bool]$Vulkan) crt=static version=0.6.0"
if (-not (Test-Path $built) -or (Get-Content $built -Raw).Trim() -ne $wanted) {
    & (Join-Path $PSScriptRoot "build-transcribe.ps1") -Vulkan:$Vulkan
}
$env:TRANSCRIBE_DIR = $prefix
$out = Join-Path $root "build\installers"
New-Item -ItemType Directory -Force $out | Out-Null
Push-Location (Join-Path $root "app")
try {
    cargo build --release --locked
    if ($LASTEXITCODE) { throw "cargo build failed" }
    Copy-Item "target\release\subtle.exe" (Join-Path $out "Subtle_${version}_x64.exe") -Force
    if ($Installer) {
        # Asked of the PATH: Windows PowerShell stops at a missing command's error output.
        if (-not (Get-Command cargo-tauri -ErrorAction SilentlyContinue)) { cargo install --locked tauri-cli --version "^2" }
        if (-not (Get-Command cargo-about -ErrorAction SilentlyContinue)) { cargo install --locked cargo-about --features cli }
        $bash = Join-Path ${env:ProgramFiles} "Git\bin\bash.exe"
        if (-not (Test-Path $bash)) { throw "legal.sh needs Git for Windows' bash" }
        & $bash (Join-Path $root "packaging\legal.sh") windows
        if ($LASTEXITCODE) { throw "legal.sh failed" }
        cargo tauri build --config tauri.bundle.json --bundles nsis -- --locked
        if ($LASTEXITCODE) { throw "cargo tauri build failed" }
        Copy-Item "target\release\bundle\nsis\Subtle_${version}_x64-setup.exe" $out -Force
    }
} finally { Pop-Location }
Get-ChildItem $out | Format-Table Name, Length
