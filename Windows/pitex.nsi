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
!include "TextFunc.nsh"
!include "WordFunc.nsh"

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

!macro ResolvePowerShell OUT
  ${If} ${FileExists} "$WINDIR\Sysnative\WindowsPowerShell\v1.0\powershell.exe"
    StrCpy ${OUT} "$WINDIR\Sysnative\WindowsPowerShell\v1.0\powershell.exe"
  ${Else}
    StrCpy ${OUT} "$SYSDIR\WindowsPowerShell\v1.0\powershell.exe"
  ${EndIf}
!macroend

Section "Install"
  ; Refuse to overwrite this install tree while any executable under its bin\
  ; folder is still running (pitex.exe, pitex-preview.exe, gspawn helpers);
  ; otherwise File /r replaces unlocked files before failing on a locked one.
  ; Skip the check on a fresh install where $INSTDIR\bin does not exist yet.
  ${If} ${FileExists} "$INSTDIR\bin\*.*"
    !insertmacro ResolvePowerShell $R0
    StrCpy $0 "$INSTDIR\bin"
    System::Call 'kernel32::SetEnvironmentVariable(t "PITEX_INSTALL_BIN", t r0)'
    nsExec::ExecToStack '"$R0" -NoProfile -Command "if (-not $$env:PITEX_INSTALL_BIN) { exit 2 }; $$dir = $$env:PITEX_INSTALL_BIN.Replace([char]47, [char]92).TrimEnd([char]92) + [char]92; if (Get-CimInstance Win32_Process -ErrorAction Stop | Where-Object { $$_.ExecutablePath -and $$_.ExecutablePath.Replace([char]47, [char]92).StartsWith($$dir, [StringComparison]::OrdinalIgnoreCase) }) { exit 3 }; exit 0"'
    Pop $0
    Pop $1
    ${If} $0 == "3"
      MessageBox MB_ICONSTOP "Close ${NAME} before installing it." /SD IDOK
      SetErrorLevel 1
      Quit
    ${ElseIf} $0 != "0"
      MessageBox MB_OKCANCEL|MB_ICONEXCLAMATION "Could not check whether ${NAME} is running. Close ${NAME} if it is open, then choose OK to install it." /SD IDCANCEL IDOK installChecked
      SetErrorLevel 1
      Quit
    ${EndIf}
  ${EndIf}
  installChecked:
  ; File /r stops at the first file another program holds and leaves the ones
  ; before it already new, so refuse before the first one is replaced.
  ${If} ${FileExists} "$INSTDIR\installed-files.txt"
    FileOpen $0 "$INSTDIR\installed-files.txt" r
    ${Do}
      ClearErrors
      FileRead $0 $1
      ${If} ${Errors}
        ${ExitDo}
      ${EndIf}
      ${TrimNewLines} "$1" $1
      ; FileOpen drops a `/` from the name and would create another file.
      ${WordReplace} "$1" "/" "\" "+" $1
      ${If} ${FileExists} "$INSTDIR\$1"
        FileOpen $2 "$INSTDIR\$1" a
        ${If} $2 == ""
          ; A read-only file only looks held, so look again without that.
          ${GetFileAttributes} "$INSTDIR\$1" "READONLY" $3
          ${If} $3 == 1
            SetFileAttributes "$INSTDIR\$1" NORMAL
            FileOpen $2 "$INSTDIR\$1" a
            SetFileAttributes "$INSTDIR\$1" READONLY|ARCHIVE
          ${EndIf}
        ${EndIf}
        ${If} $2 == ""
          MessageBox MB_ICONSTOP "Another program is using $INSTDIR\$1. Close it before installing ${NAME}." /SD IDOK
          SetErrorLevel 1
          Quit
        ${EndIf}
        FileClose $2
      ${EndIf}
    ${Loop}
    FileClose $0
  ${EndIf}
  ; Snapshot the previous release's file list before extraction so we only
  ; prune obsolete files and empty directories after File /r succeeds; a failed
  ; extraction then leaves the prior install intact.
  InitPluginsDir
  Delete "$PLUGINSDIR\old-installed-files.txt"
  ${If} ${FileExists} "$INSTDIR\installed-files.txt"
    StrCpy $0 "$INSTDIR\installed-files.txt"
    StrCpy $1 "$PLUGINSDIR\old-installed-files.txt"
    System::Call 'kernel32::CopyFile(t r0, t r1, i 0)'
  ${EndIf}
  SetOutPath "$INSTDIR"
  ; A locked file must fail the install instead of relaunching a partial copy.
  ClearErrors
  File /r "dist\${ZIPROOT}\*.*"
  ${If} ${Errors}
    SetErrorLevel 1
    Quit
  ${EndIf}
  ; Delete the files the installed bundle listed and this one dropped, plus any
  ; directories emptied by that prune. Names that leave $INSTDIR are ignored;
  ; paths reach PowerShell through the environment. The command sits in NSIS
  ; single quotes, so `\` and `/` are spelled as character codes and split with
  ; String.Split, not the regex `-split`.
  ${If} ${FileExists} "$PLUGINSDIR\old-installed-files.txt"
    !insertmacro ResolvePowerShell $R0
    StrCpy $0 "$INSTDIR"
    System::Call 'kernel32::SetEnvironmentVariable(t "PITEX_INSTALL_DIR", t r0)'
    StrCpy $0 "$PLUGINSDIR\old-installed-files.txt"
    System::Call 'kernel32::SetEnvironmentVariable(t "PITEX_OLD_LIST", t r0)'
    StrCpy $0 "$INSTDIR\installed-files.txt"
    System::Call 'kernel32::SetEnvironmentVariable(t "PITEX_NEW_LIST", t r0)'
    nsExec::ExecToStack '"$R0" -NoProfile -Command "$$o=$$env:PITEX_OLD_LIST;$$l=$$env:PITEX_NEW_LIST;$$i=$$env:PITEX_INSTALL_DIR;if(!$$i -or ![IO.File]::Exists($$o) -or ![IO.File]::Exists($$l)){exit 0};$$c=[IO.Path];$$s=[char[]](92,47);$$p=$$c::GetFullPath($$i).TrimEnd($$s)+$$c::DirectorySeparatorChar;$$k=@{};[IO.File]::ReadAllLines($$l)|%{$$k[$$_.Replace([char]47,[char]92).ToLowerInvariant()]=1};$$ds=@{};[IO.File]::ReadAllLines($$o)|%{if(!$$_ -or $$k[$$_.Replace([char]47,[char]92).ToLowerInvariant()] -or $$c::IsPathRooted($$_) -or ($$_.Split($$s) -contains [string]::new([char]46,2))){return};$$t=Join-Path $$p $$_;Remove-Item -LiteralPath $$t -Force -ErrorAction SilentlyContinue;for($$d=$$c::GetDirectoryName($$t);$$d -and $$d.StartsWith($$p,[StringComparison]::OrdinalIgnoreCase);$$d=$$c::GetDirectoryName($$d)){$$ds[$$d]=1}};$$ds.Keys|Sort-Object Length -Descending|%{try{[IO.Directory]::Delete($$_,$$false)}catch{}}"'
    Pop $0
    Pop $1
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
!system 'node uninstall-files.mjs "dist\${ZIPROOT}" > uninstall-files.nsh' = 0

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
  ; Any running executable under this install's bin\ holds its files. Other
  ; copies are a different install and are left running. The path reaches
  ; PowerShell through the environment, never as script text.
  ${If} ${FileExists} "$INSTDIR\bin\*.*"
    !insertmacro ResolvePowerShell $R0
    StrCpy $0 "$INSTDIR\bin"
    System::Call 'kernel32::SetEnvironmentVariable(t "PITEX_UNINSTALL_BIN", t r0)'
    nsExec::ExecToStack '"$R0" -NoProfile -Command "if (-not $$env:PITEX_UNINSTALL_BIN) { exit 2 }; $$dir = $$env:PITEX_UNINSTALL_BIN.Replace([char]47, [char]92).TrimEnd([char]92) + [char]92; if (Get-CimInstance Win32_Process -ErrorAction Stop | Where-Object { $$_.ExecutablePath -and $$_.ExecutablePath.Replace([char]47, [char]92).StartsWith($$dir, [StringComparison]::OrdinalIgnoreCase) }) { exit 3 }; exit 0"'
    Pop $0
    Pop $1
    ${If} $0 == "3"
      MessageBox MB_ICONSTOP "Close ${NAME} before uninstalling it."
      Abort
    ${ElseIf} $0 != "0"
      MessageBox MB_OKCANCEL|MB_ICONEXCLAMATION "Could not check whether ${NAME} is running. Close ${NAME} if it is open, then choose OK to uninstall it." /SD IDCANCEL IDOK checked
      Abort
    ${EndIf}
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
  ; A later install in another folder owns the shortcuts and both keys.
  ReadRegStr $0 HKCU "Software\${REGKEY}" "InstallDir"
  ${If} $0 == $INSTDIR
  ${OrIfNot} ${FileExists} "$0\bin\${BINARY}"
    Delete "$SMPROGRAMS\${NAME}\${NAME}.lnk"
    Delete "$SMPROGRAMS\${NAME}\Uninstall ${NAME}.lnk"
    RMDir "$SMPROGRAMS\${NAME}"
    Delete "$DESKTOP\${NAME}.lnk"
    DeleteRegKey HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\${REGKEY}"
    DeleteRegKey HKCU "Software\${REGKEY}"
  ${EndIf}
SectionEnd
