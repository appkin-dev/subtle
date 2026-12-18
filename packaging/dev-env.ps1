# Puts this PowerShell into Visual Studio's x64 build environment and has CMake use Ninja,
# as the speech engine's native build (transcribe-cpp-sys, CMake) needs on Windows:
# MSBuild cannot build through the short path that crate builds in.
#   . packaging\dev-env.ps1      (dot-sourced: the environment stays in this shell)
$vswhere = Join-Path ${env:ProgramFiles(x86)} "Microsoft Visual Studio\Installer\vswhere.exe"
if (-not (Test-Path $vswhere)) { throw "Visual Studio (or its Build Tools) with C++ is needed: https://visualstudio.microsoft.com/downloads/" }
$vs = & $vswhere -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
if (-not $vs) { throw "Visual Studio has no C++ tools: add 'Desktop development with C++' in the Visual Studio Installer" }
$vcvars = Join-Path $vs "VC\Auxiliary\Build\vcvars64.bat"
cmd /c "`"$vcvars`" >nul && set" | ForEach-Object {
    if ($_ -match '^(.*?)=(.*)$') { Set-Item -Path "env:$($Matches[1])" -Value $Matches[2] }
}
$env:CMAKE_GENERATOR = "Ninja"
if (-not (Get-Command cmake -ErrorAction SilentlyContinue)) { throw "CMake is needed: install it, or Visual Studio's 'C++ CMake tools for Windows'" }
if (-not (Get-Command ninja -ErrorAction SilentlyContinue)) { throw "Ninja is needed: Visual Studio's 'C++ CMake tools for Windows' brings it" }
Write-Host "Visual Studio: $vs"
