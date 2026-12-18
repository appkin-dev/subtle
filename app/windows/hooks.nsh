; Subtle's installer hooks (tauri.windows.conf.json). Subtle is one program now, Subtle.exe;
; earlier versions ran a Python core beside it from core\. The install folder also holds what is
; not the installer's (run.cmd's venv: the app before the installer lived in
; %LOCALAPPDATA%\Subtle), so they touch Subtle's own files only.

!macro SUBTLE_QUIT
  ; Ask the Subtle that runs to quit as Quit in its tray does: it saves a running meeting
  ; first (up to 2 minutes). Then end whatever still runs from this folder, such as
  ; `Subtle.exe mcp`, the MCP server Claude Desktop keeps (and may restart meanwhile), and
  ; an earlier version's core. Their files are in use until then. nsExec truncates a
  ; command past 1024 characters.
  ${If} ${FileExists} "$INSTDIR\${MAINBINARYNAME}.exe"
    DetailPrint "Waiting for Subtle to save and quit..."
    System::Call 'Kernel32::SetEnvironmentVariable(t "SUBTLE_DIR", t "$INSTDIR")'
    nsExec::Exec /TIMEOUT=150000 `"$SYSDIR\WindowsPowerShell\v1.0\powershell.exe" -NoProfile -NonInteractive -Command "$$dir = $$env:SUBTLE_DIR + '\'; function Mine { @(Get-CimInstance Win32_Process | Where-Object { $$_.ExecutablePath -and $$_.ExecutablePath.StartsWith($$dir, [StringComparison]::OrdinalIgnoreCase) }) }; $$app = @(Mine | Where-Object { $$_.CommandLine -notlike '* mcp*' } | ForEach-Object { Get-Process -Id $$_.ProcessId -ErrorAction SilentlyContinue }); if ($$app) { Start-Process -FilePath ($$dir + '${MAINBINARYNAME}.exe') -ArgumentList '--quit' -WindowStyle Hidden; $$app | Wait-Process -Timeout 120 -ErrorAction SilentlyContinue }; Mine | ForEach-Object { Stop-Process -Id $$_.ProcessId -Force -ErrorAction SilentlyContinue }"`
    Pop $0
  ${EndIf}
  ; An earlier version's Python core, beside the shell it was: gone for good.
  ${If} ${FileExists} "$INSTDIR\core\subtle-core.exe"
    RMDir /r "$INSTDIR\core"
  ${EndIf}
!macroend

!macro NSIS_HOOK_PREINSTALL
  !insertmacro SUBTLE_QUIT
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  !insertmacro SUBTLE_QUIT
!macroend
