; NSIS installer template for CortexEnv on Windows (Phase 28, TODO 408).
;
; Build (on Windows, after `cargo build --release`):
;   makensis /DVERSION=0.1.0 packaging\windows\cortexenv.nsi
;
; Produces cortexenv-<version>-windows-x86_64-setup.exe installing the
; binaries under Program Files\CortexEnv and adding it to the user PATH.
; TEMPLATE: not built or tested in the dev VM (no makensis there).

!ifndef VERSION
  !define VERSION "0.1.0"
!endif
!define BIN_DIR "..\..\target\release"

Name "CortexEnv ${VERSION}"
OutFile "cortexenv-${VERSION}-windows-x86_64-setup.exe"
InstallDir "$PROGRAMFILES64\CortexEnv"
RequestExecutionLevel admin
Unicode True

Page directory
Page instfiles
UninstPage uninstConfirm
UninstPage instfiles

Section "CortexEnv"
  SetOutPath "$INSTDIR"
  File "${BIN_DIR}\cortexenv.exe"
  File "${BIN_DIR}\cortexenv-server.exe"
  File "${BIN_DIR}\cortexenv-supervisor.exe"
  File "${BIN_DIR}\cortexenv-js-helper.exe"
  File "${BIN_DIR}\cortexenv-wasm-helper.exe"
  File "${BIN_DIR}\cortexenv-mcp.exe"
  File "..\..\README.md"
  File "..\..\LICENSE"
  WriteUninstaller "$INSTDIR\uninstall.exe"
  WriteRegStr HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\CortexEnv" \
    "DisplayName" "CortexEnv ${VERSION}"
  WriteRegStr HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\CortexEnv" \
    "UninstallString" "$INSTDIR\uninstall.exe"
SectionEnd

Section "Uninstall"
  Delete "$INSTDIR\cortexenv.exe"
  Delete "$INSTDIR\cortexenv-server.exe"
  Delete "$INSTDIR\cortexenv-supervisor.exe"
  Delete "$INSTDIR\cortexenv-js-helper.exe"
  Delete "$INSTDIR\cortexenv-wasm-helper.exe"
  Delete "$INSTDIR\cortexenv-mcp.exe"
  Delete "$INSTDIR\README.md"
  Delete "$INSTDIR\LICENSE"
  Delete "$INSTDIR\uninstall.exe"
  RMDir "$INSTDIR"
  DeleteRegKey HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\CortexEnv"
SectionEnd
