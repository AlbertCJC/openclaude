; OpenClaude desktop installer: the program, its built-in skills and the
; licenses, installed for the current user (no administrator prompt).
;
; Built by rust/installer/build.ps1, which passes VERSION (from package.json),
; OC_GUI_EXE (the built exe) and ROOT (the repo) as /D defines, and tested by
; smoke.ps1. NSIS locally: `choco install nsis`.
;
; Silent installs (/S) exit with 0, 2 when OpenClaude is open and won't close,
; or 3 when the folder can't be written to.

!ifndef VERSION
  !define VERSION "0.0.0"
!endif
!ifndef OC_GUI_EXE
  !error "OC_GUI_EXE not defined - run rust/installer/build.ps1"
!endif
!ifndef ROOT
  !error "ROOT not defined - run rust/installer/build.ps1"
!endif

!include "LogicLib.nsh"
!include "FileFunc.nsh"
!include "MUI2.nsh"

!define EXE "OpenClaude.exe"
!define RUN_KEY "Software\Microsoft\Windows\CurrentVersion\Run"
!define UNINSTALL_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\OpenClaude"
; Everything but the program goes in a folder only Setup uses, replaced and
; removed as a whole: people can install into a folder that has files of theirs.
!define RESOURCES "$INSTDIR\openclaude-resources"

Name "OpenClaude"
OutFile "OpenClaude-Setup.exe"
; Properties > Details of Setup. VIProductVersion needs four numbers.
VIProductVersion "${VERSION}.0"
VIAddVersionKey "ProductName" "OpenClaude"
VIAddVersionKey "FileDescription" "OpenClaude installer"
VIAddVersionKey "FileVersion" "${VERSION}"
VIAddVersionKey "ProductVersion" "${VERSION}"
VIAddVersionKey "LegalCopyright" "Copyright (c) 2026 AlbertCJC, MIT License"
InstallDir "$LOCALAPPDATA\Programs\OpenClaude"
InstallDirRegKey HKCU "Software\OpenClaude" "InstallDir"
RequestExecutionLevel user
Unicode true
SetCompressor /SOLID lzma
BrandingText "OpenClaude ${VERSION}"

!define MUI_ICON "..\assets\icon.ico"
!define MUI_UNICON "..\assets\icon.ico"
!define MUI_ABORTWARNING
!define MUI_FINISHPAGE_RUN
!define MUI_FINISHPAGE_RUN_TEXT "Launch OpenClaude"
!define MUI_FINISHPAGE_RUN_FUNCTION Launch
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "English"

; Ask a running OpenClaude to close and wait up to 10 seconds. It is never
; killed, so what it has is saved; a reply in progress stops, as on closing it. oc-gui.exe is its name before 0.5.0.
!macro CloseApp un
  Function ${un}IsRunning ; $0 = "0" when it is
    ; Full paths: Setup usually runs from Downloads, where cmd would look first.
    nsExec::Exec `"$SYSDIR\cmd.exe" /c $SYSDIR\tasklist.exe /NH /FI "IMAGENAME eq ${EXE}" /FI "USERNAME eq %USERNAME%" | $SYSDIR\find.exe "${EXE}"`
    Pop $0
    ${If} $0 != "0"
      nsExec::Exec `"$SYSDIR\cmd.exe" /c $SYSDIR\tasklist.exe /NH /FI "IMAGENAME eq oc-gui.exe" /FI "USERNAME eq %USERNAME%" | $SYSDIR\find.exe "oc-gui.exe"`
      Pop $0
    ${EndIf}
  FunctionEnd

  Function ${un}CloseApp
    retry:
    Call ${un}IsRunning
    ${If} $0 != "0"
      System::Call 'kernel32::CloseHandle(p r5)' ; after Retry
      Return
    ${EndIf}
    ${If} $3 != "asked"
      StrCpy $3 "asked"
      MessageBox MB_OKCANCEL|MB_ICONINFORMATION "OpenClaude is open and will be closed. If it is still replying, that reply stops." /SD IDOK IDOK close
      SetErrorLevel 2
      Quit
    ${EndIf}
    close:
    DetailPrint "Closing OpenClaude..."
    ; While this is held the app closes without asking about replies under way.
    System::Call 'kernel32::CreateMutex(p 0, i 0, t "OpenClaudeClosing") p .r5'
    ; Hidden to the tray, it has no window that taskkill would ask.
    FindWindow $4 "Window Class" "OpenClaude"
    ${If} $4 <> 0
      SendMessage $4 ${WM_CLOSE} 0 0 /TIMEOUT=2000
    ${EndIf}
    nsExec::Exec '"$SYSDIR\taskkill.exe" /IM ${EXE}'
    Pop $0
    nsExec::Exec '"$SYSDIR\taskkill.exe" /IM oc-gui.exe'
    Pop $0
    StrCpy $2 0
    ${Do}
      Sleep 500
      Call ${un}IsRunning
      ${If} $0 != "0"
        Sleep 500 ; let Windows release the file
        System::Call 'kernel32::CloseHandle(p r5)'
        Return
      ${EndIf}
      IntOp $2 $2 + 1
    ${LoopUntil} $2 >= 20
    ; /SD: silent installs don't wait for an answer.
    MessageBox MB_RETRYCANCEL|MB_ICONEXCLAMATION "OpenClaude is still open. Close it, then choose Retry." /SD IDCANCEL IDRETRY retry
    SetErrorLevel 2
    Quit
  FunctionEnd
!macroend
!insertmacro CloseApp ""
!insertmacro CloseApp "un."

Function .onInit
  ; Before 0.5.0 a chosen folder was only recorded with the uninstaller.
  ReadRegStr $0 HKCU "Software\OpenClaude" "InstallDir"
  ${If} $0 == ""
  ${AndIf} $INSTDIR == "$LOCALAPPDATA\Programs\OpenClaude"
    ReadRegStr $0 HKCU "${UNINSTALL_KEY}" "DisplayIcon"
    ${If} ${FileExists} $0
      ${GetParent} $0 $INSTDIR
    ${EndIf}
  ${EndIf}
FunctionEnd

Function Launch
  SetOutPath $PROFILE ; the new process starts here
  Exec '"$INSTDIR\${EXE}"'
FunctionEnd

Section "Install"
  Call CloseApp

  SetOutPath $INSTDIR
  ClearErrors
  SetOverwrite try
  File "/oname=${EXE}" "${OC_GUI_EXE}"
  SetOverwrite on
  ${If} ${Errors}
    MessageBox MB_OK|MB_ICONSTOP "Can't write to $INSTDIR\${EXE}. Close OpenClaude or choose another folder, then run Setup again." /SD IDOK
    SetErrorLevel 3
    Quit
  ${EndIf}
  Delete "$INSTDIR\oc-gui.exe"

  RMDir /r "${RESOURCES}"
  SetOutPath "${RESOURCES}"
  File "${ROOT}\LICENSE"
  File "${ROOT}\THIRD_PARTY_NOTICES.md"
  SetOutPath "${RESOURCES}\skills"
  File /r /x __pycache__ "${ROOT}\skills\*.*"
  WriteUninstaller "$INSTDIR\Uninstall.exe"

  ; A shortcut's working folder is the current output folder.
  SetOutPath $PROFILE
  CreateDirectory "$SMPROGRAMS\OpenClaude"
  CreateShortcut "$SMPROGRAMS\OpenClaude\OpenClaude.lnk" "$INSTDIR\${EXE}"

  ; "Start OpenClaude when I sign in" stays on across the rename, and off if off.
  ReadRegStr $0 HKCU "${RUN_KEY}" "OpenClaude"
  ${If} $0 != ""
    WriteRegStr HKCU "${RUN_KEY}" "OpenClaude" '"$INSTDIR\${EXE}"'
  ${EndIf}

  WriteRegStr HKCU "Software\OpenClaude" "InstallDir" "$INSTDIR"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "DisplayName" "OpenClaude"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "DisplayIcon" "$INSTDIR\${EXE}"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "UninstallString" '"$INSTDIR\Uninstall.exe"'
  WriteRegStr HKCU "${UNINSTALL_KEY}" "QuietUninstallString" '"$INSTDIR\Uninstall.exe" /S'
  WriteRegStr HKCU "${UNINSTALL_KEY}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "Publisher" "OpenClaude"
  WriteRegDWORD HKCU "${UNINSTALL_KEY}" "NoModify" 1
  WriteRegDWORD HKCU "${UNINSTALL_KEY}" "NoRepair" 1
SectionEnd

Section "Uninstall"
  Call un.CloseApp

  Delete "$INSTDIR\${EXE}"
  RMDir /r "${RESOURCES}"
  Delete "$INSTDIR\Uninstall.exe"
  RMDir $INSTDIR ; only when nothing else is in it
  Delete "$SMPROGRAMS\OpenClaude\OpenClaude.lnk"
  RMDir "$SMPROGRAMS\OpenClaude"
  DeleteRegValue HKCU "${RUN_KEY}" "OpenClaude"
  DeleteRegKey HKCU "${UNINSTALL_KEY}"
  DeleteRegKey HKCU "Software\OpenClaude"

  ReadEnvStr $0 OPENCLAUDE_DATA
  ${If} $0 == ""
    StrCpy $0 "$PROFILE\.openclaude"
  ${EndIf}
  DetailPrint "Your chats and settings were kept in $0."
  MessageBox MB_OK|MB_ICONINFORMATION "Your chats and settings were kept in $0." /SD IDOK
SectionEnd
