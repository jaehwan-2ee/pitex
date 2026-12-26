; Pitex per-user installer — double-click setup, no admin rights.
;
; Builds from Windows/ after build.sh has produced dist/<PITEX_BUNDLE>:
;   makensis -DVERSION=1.0.4 -DOUTFILE=Pitex-setup.exe \
;            -DNAME="Pitex Nightly" -DBINARY=pitex-nightly.exe \
;            -DZIPROOT=pitex-nightly -DREGKEY="Pitex Nightly" pitex.nsi
;
; Installs to %LOCALAPPDATA%\Programs\<NAME> (the standard per-user
; Programs location), adds Start Menu/Desktop shortcuts and an
; Add/Remove Programs entry. Silent mode (/S) is what the in-app
; updater drives: it waits for the running copy to exit, swaps the bundle, and
; the caller relaunches the new exe.

!include "MUI2.nsh"
!include "FileFunc.nsh"
!include "LogicLib.nsh"

!ifndef VERSION
  !define VERSION "0.0.0"
!endif
!ifndef OUTFILE
  !define OUTFILE "Pitex-setup.exe"
!endif
!ifndef NAME
  !define NAME "Pitex"
!endif
!ifndef BINARY
  !define BINARY "pitex.exe"
!endif
!ifndef ZIPROOT
  !define ZIPROOT "pitex"
!endif
!ifndef REGKEY
  !define REGKEY "Pitex"
!endif
; identity.rs windows_progid_prefix for this channel.
!ifndef PROGID
  !if "${BINARY}" == "pitex-nightly.exe"
    !define PROGID "PitexNightly"
  !else
    !define PROGID "Pitex"
  !endif
!endif

Name "${NAME}"
OutFile "${OUTFILE}"
Unicode true
InstallDir "$LOCALAPPDATA\Programs\${NAME}"
InstallDirRegKey HKCU "Software\${REGKEY}" "InstallDir"
RequestExecutionLevel user

!define MUI_ABORTWARNING
!define MUI_ICON "pitex.ico"
!define MUI_UNICON "pitex.ico"
!define MUI_FINISHPAGE_RUN "$INSTDIR\bin\${BINARY}"
!define MUI_FINISHPAGE_RUN_TEXT "Launch ${NAME}"

!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "English"

Section "Install"
  ; Refuse to overwrite this install tree while another instance of it is still
  ; running; otherwise File /r replaces unlocked files before failing on the
  ; locked executable, leaving a mixed-version tree.
  checkRunning:
  StrCpy $0 "$INSTDIR\bin\${BINARY}"
  System::Call 'kernel32::SetEnvironmentVariable(t "PITEX_INSTALL_EXE", t r0)'
  nsExec::ExecToStack 'powershell -NoProfile -Command "if (-not $$env:PITEX_INSTALL_EXE) { exit 2 }; if (Get-CimInstance Win32_Process -ErrorAction Stop | Where-Object { $$_.ExecutablePath -eq $$env:PITEX_INSTALL_EXE }) { exit 3 }; exit 0"'
  Pop $0
  Pop $1
  ${If} $0 == "3"
    MessageBox MB_ICONSTOP "Close ${NAME} before installing it." /SD IDOK
    SetErrorLevel 1
    Quit
  ${ElseIf} $0 != "0"
    MessageBox MB_RETRYCANCEL|MB_ICONEXCLAMATION "Could not check whether ${NAME} is running. Retry the check or cancel setup." /SD IDCANCEL IDRETRY checkRunning
    SetErrorLevel 1
    Quit
  ${EndIf}
  ; Delete the files the installed bundle listed and this one dropped, so a
  ; module an older release shipped is not loaded by this one. Names that
  ; leave $INSTDIR are ignored; paths reach PowerShell through the environment.
  ; The command sits in NSIS single quotes, so `\` and `/` are spelled as
  ; character codes and split with String.Split, not the regex `-split`.
  InitPluginsDir
  File "/oname=$PLUGINSDIR\installed-files.txt" "dist\${ZIPROOT}\installed-files.txt"
  System::Call 'kernel32::SetEnvironmentVariable(t "PITEX_INSTALL_DIR", t "$INSTDIR")'
  System::Call 'kernel32::SetEnvironmentVariable(t "PITEX_NEW_LIST", t "$PLUGINSDIR\installed-files.txt")'
  nsExec::ExecToStack 'powershell -NoProfile -Command "$$old = Join-Path $$env:PITEX_INSTALL_DIR installed-files.txt; if (-not (Test-Path -LiteralPath $$old)) { exit 0 }; $$keep = @{}; foreach ($$n in Get-Content -LiteralPath $$env:PITEX_NEW_LIST) { $$keep[$$n.ToLowerInvariant()] = $$true }; foreach ($$n in Get-Content -LiteralPath $$old) { if (-not $$n -or $$keep.ContainsKey($$n.ToLowerInvariant()) -or [IO.Path]::IsPathRooted($$n) -or ($$n.Split([char[]](92, 47)) -contains [string]::new([char]46, 2))) { continue }; Remove-Item -LiteralPath (Join-Path $$env:PITEX_INSTALL_DIR $$n) -Force -ErrorAction SilentlyContinue }"'
  Pop $0
  Pop $1
  SetOutPath "$INSTDIR"
  ; A locked file must fail the install instead of relaunching a partial copy.
  ClearErrors
  File /r "dist\${ZIPROOT}\*.*"
  ${If} ${Errors}
    SetErrorLevel 1
    Quit
  ${EndIf}
  WriteUninstaller "$INSTDIR\uninstall.exe"
  CreateDirectory "$SMPROGRAMS\${NAME}"
  CreateShortcut "$SMPROGRAMS\${NAME}\${NAME}.lnk" "$INSTDIR\bin\${BINARY}"
  CreateShortcut "$SMPROGRAMS\${NAME}\Uninstall ${NAME}.lnk" "$INSTDIR\uninstall.exe"
  CreateShortcut "$DESKTOP\${NAME}.lnk" "$INSTDIR\bin\${BINARY}"
  WriteRegStr HKCU "Software\${REGKEY}" "InstallDir" "$INSTDIR"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\${REGKEY}" \
    "DisplayName" "${NAME}"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\${REGKEY}" \
    "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\${REGKEY}" \
    "Publisher" "jaehwan-2ee"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\${REGKEY}" \
    "UninstallString" '"$INSTDIR\uninstall.exe"'
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\${REGKEY}" \
    "InstallLocation" "$INSTDIR"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\${REGKEY}" \
    "DisplayIcon" "$INSTDIR\bin\${BINARY}"
  WriteRegDWORD HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\${REGKEY}" \
    "NoModify" 1
  WriteRegDWORD HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\${REGKEY}" \
    "NoRepair" 1
  ${GetSize} "$INSTDIR" "/S=0K" $0 $1 $2
  IntFmt $0 "0x%08X" $0
  WriteRegDWORD HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\${REGKEY}" \
    "EstimatedSize" $0
SectionEnd

; The copied tree, one Delete per file. RMDir runs only when the
; directory is empty, so a file the installer did not copy stays.
!system 'node uninstall-files.mjs "dist\${ZIPROOT}" > uninstall-files.nsh'

; The app's default-editor buttons point HKCU\Software\Classes\<ext> at
; ${PROGID}<ext> and give that ProgID an open command for the running exe.
; Remove only a ProgID whose command is still this install's, and the
; extension default only while it still names that ProgID. UserChoice is
; Windows' record of the user's pick and stays.
!macro RemoveOwnedAssociation EXT
  ReadRegStr $0 HKCU "Software\Classes\${PROGID}${EXT}\shell\open\command" ""
  StrCpy $1 '"$INSTDIR\bin\${BINARY}" "%1"'
  ${If} $0 == $1
    DeleteRegKey HKCU "Software\Classes\${PROGID}${EXT}"
    DeleteRegValue HKCU "Software\Classes\${EXT}\OpenWithProgids" "${PROGID}${EXT}"
    ReadRegStr $0 HKCU "Software\Classes\${EXT}" ""
    ${If} $0 == "${PROGID}${EXT}"
      DeleteRegValue HKCU "Software\Classes\${EXT}" ""
    ${EndIf}
  ${EndIf}
!macroend

Section "Uninstall"
  ; This install's executable holds its files. Other copies of ${BINARY}
  ; are a different process and are left running. The path reaches
  ; PowerShell through the environment, never as script text.
  StrCpy $0 "$INSTDIR\bin\${BINARY}"
  System::Call 'kernel32::SetEnvironmentVariable(t "PITEX_UNINSTALL_EXE", t r0)'
  nsExec::ExecToStack 'powershell -NoProfile -Command "if (-not $$env:PITEX_UNINSTALL_EXE) { exit 2 }; if (Get-CimInstance Win32_Process -ErrorAction Stop | Where-Object { $$_.ExecutablePath -eq $$env:PITEX_UNINSTALL_EXE }) { exit 3 }; exit 0"'
  Pop $0
  Pop $1
  ${If} $0 == "3"
    MessageBox MB_ICONSTOP "Close ${NAME} before uninstalling it."
    Abort
  ${ElseIf} $0 != "0"
    MessageBox MB_OKCANCEL|MB_ICONEXCLAMATION "Could not check whether ${NAME} is running. Close ${NAME} if it is open, then choose OK to uninstall it." /SD IDCANCEL IDOK checked
    Abort
  ${EndIf}
  checked:
  !insertmacro RemoveOwnedAssociation ".tex"
  !insertmacro RemoveOwnedAssociation ".bib"
  !insertmacro RemoveOwnedAssociation ".md"
  !insertmacro RemoveOwnedAssociation ".markdown"
  ; Before the file list: its last line, RMDir "$INSTDIR", removes the
  ; folder only once it is empty (R9W-16).
  Delete "$INSTDIR\uninstall.exe"
  !include "uninstall-files.nsh"
  Delete "$SMPROGRAMS\${NAME}\${NAME}.lnk"
  Delete "$SMPROGRAMS\${NAME}\Uninstall ${NAME}.lnk"
  RMDir "$SMPROGRAMS\${NAME}"
  Delete "$DESKTOP\${NAME}.lnk"
  DeleteRegKey HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\${REGKEY}"
  DeleteRegKey HKCU "Software\${REGKEY}"
SectionEnd
