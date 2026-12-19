; Subtle's installer hooks (tauri.windows.conf.json). Subtle is one program now, Subtle.exe;
; earlier versions ran a Python core beside it from core\. The install folder also holds what is
; not the installer's (run.cmd's venv: the app before the installer lived in
; %LOCALAPPDATA%\Subtle), so they touch Subtle's own files only.

!macro SUBTLE_QUIT
  ; Ask the Subtle that runs to quit as Quit in its tray does: it saves a running meeting
  ; first (up to 2 minutes). Then end whatever still runs from this folder, such as
  ; `Subtle.exe mcp`, the MCP server Claude Desktop keeps (and may restart meanwhile).
  ; Their files are in use until then. Up to 0.5.0 Subtle was subtle-app.exe, a shell around
  ; a Python core in core\, and knew no --quit: the shell is ended, and its core saves the
  ; meeting and quits by itself (it waits for that too). nsExec truncates a command past
  ; 1024 characters.
  ${If} ${FileExists} "$INSTDIR\${MAINBINARYNAME}.exe"
  ${OrIf} ${FileExists} "$INSTDIR\subtle-app.exe"
    DetailPrint "Waiting for Subtle to save and quit..."
    System::Call 'Kernel32::SetEnvironmentVariable(t "SUBTLE_DIR", t "$INSTDIR")'
    nsExec::Exec /TIMEOUT=150000 `"$SYSDIR\WindowsPowerShell\v1.0\powershell.exe" -NoProfile -NonInteractive -Command "$$dir = $$env:SUBTLE_DIR + '\'; $$exe = $$dir + '${MAINBINARYNAME}.exe'; function Mine { @(Get-CimInstance Win32_Process | Where-Object { $$_.ExecutablePath -and $$_.ExecutablePath.StartsWith($$dir, [StringComparison]::OrdinalIgnoreCase) }) }; $$app = @(Mine | Where-Object { $$_.CommandLine -notlike '* mcp*' } | ForEach-Object { Get-Process -Id $$_.ProcessId -ErrorAction SilentlyContinue }); if ($$app) { if (Test-Path $$exe) { Start-Process -FilePath $$exe -ArgumentList '--quit' -WindowStyle Hidden } else { $$app | Where-Object Name -eq 'subtle-app' | Stop-Process -Force }; $$app | Wait-Process -Timeout 120 -ErrorAction SilentlyContinue }; Mine | ForEach-Object { Stop-Process -Id $$_.ProcessId -Force -ErrorAction SilentlyContinue }"`
    Pop $0
  ${EndIf}
  ; What a version up to 0.5.0 left: gone for good (the template deletes subtle-app.exe and
  ; points the shortcuts at Subtle.exe itself).
  ${If} ${FileExists} "$INSTDIR\core\subtle-core.exe"
    RMDir /r "$INSTDIR\core"
  ${EndIf}
!macroend

!macro NSIS_HOOK_PREINSTALL
  !insertmacro SUBTLE_QUIT
!macroend

!macro NSIS_HOOK_POSTINSTALL
  ; Starting with Windows, as 0.5.0 set it up: Subtle.exe now. Subtle writes it again at its
  ; next start; until then the login would start a program that is gone.
  ReadRegStr $0 HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "${PRODUCTNAME}"
  ${If} $0 == "$INSTDIR\subtle-app.exe --hidden"
    WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "${PRODUCTNAME}" "$INSTDIR\${MAINBINARYNAME}.exe --hidden"
  ${EndIf}
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  !insertmacro SUBTLE_QUIT
!macroend
