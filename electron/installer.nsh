; electron-builder NSIS hooks (package.json build.nsis.include).
; If OpenClaude is already installed, update it in place with no wizard pages, then reopen it.
; A fresh install keeps the normal wizard. electron-updater runs (--updated) keep electron-builder's own flow.

!ifndef BUILD_UNINSTALLER
!include LogicLib.nsh ; this file is read before electron-builder's own includes
Var ocUpdate

; Outer installer, existing all-users install: elevate and skip the "just me / all users" page.
; (${isForAllUsers} only means the /allusers flag was passed, so it can't detect this.)
!macro customInstallMode
  ${if} $hasPerMachineInstallation == "1"
    StrCpy $isForceMachineInstall "1"
  ${endif}
!macroend

; Runs after initMultiUser has set the install mode and $INSTDIR from the registry.
!macro customInit
  StrCpy $ocUpdate "0"
  ${if} $hasPerMachineInstallation == "1"
    ${if} ${UAC_IsAdmin} ; the elevated child (or an already-elevated run): HKLM writes need admin
      StrCpy $ocUpdate "1"
    ${endif}
  ${elseif} $hasPerUserInstallation == "1"
    StrCpy $ocUpdate "1"
  ${endif}
  ${if} $ocUpdate == "1"
  ${andIfNot} ${isUpdated}
    SetSilent silent
    Banner::show /NOUNLOAD "Updating ${PRODUCT_NAME}..."
  ${else}
    StrCpy $ocUpdate "0"
  ${endif}
!macroend

!macro customInstall
  ${if} $ocUpdate == "1"
    Banner::destroy
    ${StdUtils.ExecShellAsUser} $0 "$launchLink" "open" "" ; what StartApp does (it can't be inserted twice); runs un-elevated
  ${endif}
!macroend

Function .onInstFailed
  ${if} $ocUpdate == "1"
    Banner::destroy
    MessageBox MB_ICONSTOP "Updating ${PRODUCT_NAME} failed. Close it and run Setup again." ; no /SD: shows even when silent
  ${endif}
FunctionEnd
!endif
