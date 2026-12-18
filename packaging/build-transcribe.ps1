# Builds the speech engine, transcribe.cpp with ggml, from the source the transcribe-cpp-sys
# crate carries, into app\target\transcribe\install: cargo then links it in (TRANSCRIBE_DIR),
# statically, so subtle.exe needs no DLL of it. Done once; again after an update of the crate.
#   packaging\build-transcribe.ps1             CPU, for any x64 processor from 2013 on (AVX2)
#   packaging\build-transcribe.ps1 -Vulkan     the graphics card too (needs the Vulkan SDK)
#   packaging\build-transcribe.ps1 -Native     tuned to this computer's processor only
param([switch]$Vulkan, [switch]$Native)
$ErrorActionPreference = "Stop"
. (Join-Path $PSScriptRoot "dev-env.ps1") | Out-Null
$version = "0.6.0"  # as app\Cargo.lock has it
$cargoHome = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $env:USERPROFILE ".cargo" }
$find = { Get-ChildItem (Join-Path $cargoHome "registry\src\*\transcribe-cpp-sys-$version") -Directory -ErrorAction SilentlyContinue | Select-Object -First 1 }
$src = & $find
if (-not $src) {
    Push-Location (Join-Path $PSScriptRoot "..\app"); try { cargo fetch } finally { Pop-Location }
    $src = & $find
}
if (-not $src) { throw "transcribe-cpp-sys $version is not in ${cargoHome}: run cargo fetch in app" }
$root = Join-Path $PSScriptRoot "..\app\target\transcribe"
# From a clean folder: a cached setting of an earlier build (the C runtime, the CPU) must not stay.
Remove-Item -Recurse -Force (Join-Path $root "build"), (Join-Path $root "install") -ErrorAction SilentlyContinue
$cpu = if ($Native) { @("-DGGML_NATIVE=ON") } else { @("-DGGML_NATIVE=OFF", "-DGGML_AVX=ON", "-DGGML_AVX2=ON", "-DGGML_FMA=ON", "-DGGML_F16C=ON", "-DGGML_BMI2=ON") }
$gpu = if ($Vulkan) {
    if (-not $env:VULKAN_SDK) { throw "-Vulkan needs the Vulkan SDK (https://vulkan.lunarg.com/sdk/home#windows), and VULKAN_SDK set" }
    @("-DTRANSCRIBE_VULKAN=ON")
} else { @("-DTRANSCRIBE_VULKAN=OFF") }
$configure = @(
    "-S", $src.FullName, "-B", (Join-Path $root "build"), "-G", "Ninja", "-DCMAKE_BUILD_TYPE=Release",
    "-DCMAKE_INSTALL_PREFIX=$(Join-Path $root 'install')",
    "-DTRANSCRIBE_INSTALL=ON", "-DTRANSCRIBE_BUILD_TESTS=OFF", "-DTRANSCRIBE_BUILD_EXAMPLES=OFF", "-DTRANSCRIBE_BUILD_TOOLS=OFF",
    "-DTRANSCRIBE_BUILD_SHARED=OFF", "-DTRANSCRIBE_USE_OPENMP=OFF", "-DTRANSCRIBE_USE_SYSTEM_BLAS=OFF",
    "-DCMAKE_MSVC_RUNTIME_LIBRARY=MultiThreaded"  # the C runtime linked in, as cargo links Subtle's (app\.cargo\config.toml)
) + $cpu + $gpu
& cmake @configure
if ($LASTEXITCODE) { throw "CMake could not configure transcribe.cpp" }
cmake --build (Join-Path $root "build")
if ($LASTEXITCODE) { throw "transcribe.cpp did not build" }
cmake --install (Join-Path $root "build")
if ($LASTEXITCODE) { throw "transcribe.cpp did not install" }
# What it was built for: build-windows.ps1 builds it again when that changes.
"cpu=$(if ($Native) { 'native' } else { 'avx2' }) vulkan=$([int][bool]$Vulkan) crt=static version=$version" | Set-Content (Join-Path $root "install\subtle-build.txt")
