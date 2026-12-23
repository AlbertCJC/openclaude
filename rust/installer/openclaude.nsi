; OpenClaude native desktop installer (docs/rust-desktop-plan.md P5).
;
; Ships exactly ONE file: oc-gui.exe. The Rust app needs no node.exe, no
; .next, no node_modules — unlike the retired Tauri bundle, which shipped the
; whole Next.js server as sidecar resources.
;
; Built by rust/installer/build.ps1, which passes OC_GUI_EXE (release exe path)
; and VERSION (from package.json) as /D defines. NSIS locally: `choco install nsis`.

!ifndef VERSION
  !define VERSION "0.0.0"
!endif

!ifndef OC_GUI_EXE
  !error "OC_GUI_EXE not defined - run rust/installer/build.ps1"
!endif

Name "OpenClaude ${VERSION}"
OutFile "OpenClaude-Setup.exe"
InstallDir "$LOCALAPPDATA\Programs\OpenClaude"
InstallDirRegKey HKCU "Software\OpenClaude" "InstallDir"
RequestExecutionLevel user
Unicode true
SetCompressor /SOLID lzma

; Icons come straight from the shared asset (rust/assets/icon.ico).
Icon "..\assets\icon.ico"
UninstallIcon "..\assets\icon.ico"

Page directory
Page instfiles

Section "Install"
  SetOutPath $INSTDIR
  File /oname=oc-gui.exe "${OC_GUI_EXE}"
  WriteUninstaller "$INSTDIR\Uninstall.exe"

  CreateDirectory "$SMPROGRAMS\OpenClaude"
  ; The working directory is explicit (`%USERPROFILE%`) so the app never depends on the install/launch dir.
  nsExec::ExecToLog `powershell -NoProfile -Command "$$s=(New-Object -ComObject WScript.Shell).CreateShortcut('$SMPROGRAMS\OpenClaude\OpenClaude.lnk'); $$s.TargetPath='$INSTDIR\oc-gui.exe'; $$s.WorkingDirectory='$PROFILE'; $$s.Save()"`

  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\OpenClaude" "DisplayName" "OpenClaude"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\OpenClaude" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\OpenClaude" "DisplayIcon" "$INSTDIR\oc-gui.exe"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\OpenClaude" "UninstallString" "$INSTDIR\Uninstall.exe"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\OpenClaude" "Publisher" "OpenClaude"
  WriteRegDWORD HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\OpenClaude" "NoModify" 1
  WriteRegDWORD HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\OpenClaude" "NoRepair" 1
SectionEnd

Section "Uninstall"
  Delete "$INSTDIR\oc-gui.exe"
  Delete "$INSTDIR\Uninstall.exe"
  RMDir $INSTDIR
  Delete "$SMPROGRAMS\OpenClaude\OpenClaude.lnk"
  RMDir "$SMPROGRAMS\OpenClaude"
  DeleteRegKey HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\OpenClaude"
  DeleteRegKey HKCU "Software\OpenClaude"
SectionEnd
