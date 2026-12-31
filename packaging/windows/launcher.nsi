Unicode True
RequestExecutionLevel user
ManifestDPIAware true
SetCompressor /SOLID lzma
!include "MUI2.nsh"
!include "LogicLib.nsh"
!if "${CHANNEL}" == "nightly"
!define PRODUCT "BMCBL Nightly"
!else
!define PRODUCT "BMCBL"
!endif
!define KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\${PRODUCT}"
!define MUI_ICON "${APP_ICON}"
!define MUI_UNICON "${APP_ICON}"
VIProductVersion "${PRODUCT_VERSION}"
VIAddVersionKey "ProductName" "${PRODUCT}"
VIAddVersionKey "FileDescription" "${PRODUCT} Installer"
VIAddVersionKey "ProductVersion" "${VERSION}"
VIAddVersionKey "FileVersion" "${VERSION}"
VIAddVersionKey "LegalCopyright" "BMCBL contributors"
Name "${PRODUCT}"
OutFile "${OUTPUT}"
InstallDir "$LOCALAPPDATA\Programs\${PRODUCT}"
ShowInstDetails show
ShowUninstDetails show
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "English"
!insertmacro MUI_LANGUAGE "SimpChinese"
!insertmacro MUI_LANGUAGE "TradChinese"
!insertmacro MUI_LANGUAGE "Japanese"
!insertmacro MUI_LANGUAGE "Korean"

Function .onInit
  SetShellVarContext current
  SetRegView 64
  ReadRegStr $0 HKCU "${KEY}" "InstallLocation"
  StrCmp $0 "" +2
  StrCpy $INSTDIR $0
FunctionEnd

Section "Launcher"
  ; Do not replace an unrelated portable copy or another channel's install.
  ReadRegStr $0 HKCU "${KEY}" "InstallLocation"
  ${If} $0 != ""
  ${AndIf} $0 != $INSTDIR
    Abort "Uninstall the existing copy before changing its location."
  ${EndIf}
  ${If} $0 == ""
    IfFileExists "$INSTDIR\BMCBL.exe" 0 +2
    Abort "Choose a different directory: BMCBL.exe already exists."
    IfFileExists "$INSTDIR\Uninstall-BMCBL.exe" 0 +2
    Abort "Choose a different directory: Uninstall-BMCBL.exe already exists."
  ${EndIf}
  SetOutPath "$INSTDIR"
  File "/oname=BMCBL.exe" "${LAUNCHER}"
  WriteUninstaller "$INSTDIR\Uninstall-BMCBL.exe"
  CreateShortcut "$SMPROGRAMS\${PRODUCT}.lnk" "$INSTDIR\BMCBL.exe"
  WriteRegStr HKCU "${KEY}" "DisplayName" "${PRODUCT}"
  WriteRegStr HKCU "${KEY}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "${KEY}" "Publisher" "BMCBL"
  WriteRegStr HKCU "${KEY}" "DisplayIcon" "$INSTDIR\BMCBL.exe"
  WriteRegStr HKCU "${KEY}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKCU "${KEY}" "UninstallString" '"$INSTDIR\Uninstall-BMCBL.exe"'
  WriteRegStr HKCU "${KEY}" "QuietUninstallString" '"$INSTDIR\Uninstall-BMCBL.exe" /S'
  WriteRegDWORD HKCU "${KEY}" "NoModify" 1
  WriteRegDWORD HKCU "${KEY}" "NoRepair" 1
SectionEnd

Section "Uninstall"
  SetShellVarContext current
  SetRegView 64
  ReadRegStr $0 HKCU "${KEY}" "InstallLocation"
  StrCmp $0 $INSTDIR +2
  Abort "This is not the registered installation directory."
  ; Never recursively delete this directory: it may contain instances, saves
  ; or other user files and the installation path is user-selected.
  ClearErrors
  Delete "$INSTDIR\BMCBL.exe"
  IfErrors 0 +2
  Abort "Close BMCBL and try again."
  Delete "$INSTDIR\Uninstall-BMCBL.exe"
  Delete "$SMPROGRAMS\${PRODUCT}.lnk"
  DeleteRegKey HKCU "${KEY}"
  RMDir "$INSTDIR"
SectionEnd
